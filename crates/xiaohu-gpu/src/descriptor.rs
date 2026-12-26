//! Descriptor heaps: zeroed memory, with handles that are plain addresses
//! (CPU and GPU alike, as on the console).
//!
//! Descriptor sizes: views 32 bytes and samplers 16, the size of RDNA 2's
//! image and sampler descriptors, so a title that copies descriptors itself
//! moves whole ones. Render target and depth views are ours alone; 128 bytes
//! leaves room for whatever stride a title assumes.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::object::{self, DESCRIPTOR_HEAP, E_INVALIDARG, HRESULT, Iid, Object, Table, This, guid};
use crate::resource::{Memory, PAGEABLE_IIDS};

pub(crate) mod host;
#[cfg(test)]
mod read_tests;
pub(crate) mod stage;

/// Offline translation as on a host whose view heap ends in the null slot
/// `null_slot`: the translator gets the two clamps the game sets from its
/// heap (`host::probe_view_limit`), the heap's null slot and the end of the
/// title's slots.
pub fn translate_as_host(null_slot: u32) {
    xiaohu_shader::emit::set_view_heap_limit(null_slot);
    xiaohu_shader::emit::set_view_title_limit(host::title_end(null_slot.saturating_add(1)));
}

const HEAP_IIDS: [Iid; 4] = [
    guid(
        0x8efb471d,
        0x616c,
        0x4f49,
        [0x90, 0xf7, 0x12, 0x7b, 0xb7, 0x63, 0xfa, 0x51],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct HeapDesc {
    kind: u32,
    count: u32,
    flags: u32,
    nodes: u32,
}

impl HeapDesc {
    fn shader_visible(self) -> bool {
        self.flags & SHADER_VISIBLE != 0 && matches!(self.kind, VIEWS_KIND | SAMPLERS)
    }
}

/// Newer titles (the title) pass the description followed by
/// memory of their own for the descriptors: an address and its size in
/// bytes, or a null address to have the heap allocate (inferred from the
/// title's call sites; older titles pass the plain description).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct Placement {
    address: u64,
    size: u64,
}

#[cfg(test)]
impl HeapDesc {
    /// A shader-visible heap of `count` views.
    pub(crate) fn views(count: u32) -> Self {
        Self { kind: VIEWS_KIND, count, flags: SHADER_VISIBLE, nodes: 0 }
    }
}

#[repr(C)]
pub(crate) struct Heap {
    object: Object,
    desc: HeapDesc,
    /// The first descriptor: in `memory`, or in the title's own memory.
    pub(crate) start: u64,
    memory: Option<Memory>,
    /// Shader-visible view and sampler heaps get a host heap with the same
    /// descriptor order when a draw first uses them (decision 0007, step
    /// 3); slots written before wait in `pending`.
    host: std::sync::OnceLock<std::sync::Arc<host::HostHeap>>,
    pending: std::sync::Mutex<PendingSlots>,
}

/// Slots written into a shader-visible heap before its host heap was made.
/// After a failed creation, `retry` deduplicates further queued writes and
/// limits retries to one immediate attempt followed by a 1-second cooldown.
#[derive(Default)]
struct PendingSlots {
    slots: Vec<u32>,
    retry: Option<Box<HeapRetry>>,
}

struct HeapRetry {
    seen: std::collections::HashSet<u32>,
    next: std::time::Instant,
}

impl PendingSlots {
    fn queue(&mut self, index: u32) {
        if let Some(retry) = &mut self.retry {
            if retry.seen.insert(index) {
                self.slots.push(index);
            }
        } else {
            self.slots.push(index);
        }
    }

    fn note_failure(&mut self, now: std::time::Instant) {
        if let Some(retry) = &mut self.retry {
            retry.next = now + std::time::Duration::from_secs(1);
        } else {
            let mut seen = std::collections::HashSet::new();
            self.slots.retain(|&i| seen.insert(i));
            self.retry = Some(Box::new(HeapRetry { seen, next: now }));
        }
    }
}

pub(crate) fn heap<'a>(this: This) -> &'a Heap {
    // SAFETY: called from descriptor heap methods only.
    unsafe { &*this.cast::<Heap>() }
}

impl Heap {
    /// Whether this is a sampler heap.
    pub(crate) fn samplers(&self) -> bool {
        self.desc.kind == SAMPLERS
    }

    /// The host heap, made on first use from what the title wrote so far.
    /// Made late because a host view heap the size of the title's
    /// costs over 100 MB of commit, which its boot needs for its page pool.
    pub(crate) fn host(&self) -> Option<&host::HostHeap> {
        self.host_with(std::time::Instant::now, host::HostHeap::new)
    }

    /// Returns the host heap if published, waiting for an in-progress replay
    /// to finish so slot frees/returns cannot miss a just-replayed record.
    /// Never starts a new heap allocation.
    fn host_after_replay(&self) -> Option<&host::HostHeap> {
        if let Some(h) = self.host.get() {
            return Some(h);
        }
        let _pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        self.host.get().map(std::sync::Arc::as_ref)
    }

    fn host_with(
        &self,
        now: impl Fn() -> std::time::Instant,
        make: impl FnOnce(bool, u32) -> Option<host::HostHeap>,
    ) -> Option<&host::HostHeap> {
        if let Some(h) = self.host.get() {
            return Some(h);
        }
        if !self.desc.shader_visible() {
            return None;
        }
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(h) = self.host.get() {
            return Some(h);
        }
        let step = u64::from(increment(self.desc.kind)?);
        if pending.retry.as_ref().is_some_and(|r| now() < r.next) {
            return None;
        }
        let Some(h) = make(self.samplers(), self.desc.count) else {
            pending.note_failure(now());
            return None;
        };
        for i in std::mem::take(&mut *pending).slots {
            h.mirror(i, self.start + u64::from(i) * step, false);
        }
        let host = self.host.get_or_init(|| std::sync::Arc::new(h));
        drop(pending);
        if !self.samplers() && crate::perf_flags::heap_pass_preresolve() {
            crate::draw::register_heap_for_preresolve(host, (self.start, step, self.desc.count));
        }
        Some(host)
    }

    /// The handle of descriptor `index` of this heap.
    pub(crate) fn handle(&self, index: u32) -> Option<u64> {
        let step = u64::from(increment(self.desc.kind)?);
        (index < self.desc.count).then(|| self.start + u64::from(index) * step)
    }

    /// `(start, step, count)` of this heap's descriptor records, computed once
    /// before a pass over many slots.
    pub(crate) fn layout(&self) -> Option<(u64, u64, u32)> {
        let step = u64::from(increment(self.desc.kind)?);
        Some((self.start, step, self.desc.count))
    }

    /// The descriptor index of `handle` in this heap, if it lies in it.
    pub(crate) fn index(&self, handle: u64) -> Option<u32> {
        let step = u64::from(increment(self.desc.kind)?);
        let at = handle.checked_sub(self.start)?;
        let index = at / step;
        (index < u64::from(self.desc.count)).then_some(index as u32)
    }

    /// The handle past this heap's last descriptor (its start for a kind
    /// with no step, where [`Heap::index`] finds none). A handle at or past
    /// the start lies in the heap exactly when it is below this: for
    /// integers, floor((handle - start) / step) < count is
    /// handle - start < step * count. A run of handles from one that lies in
    /// the heap is so tested with no division.
    pub(crate) fn end(&self) -> u64 {
        increment(self.desc.kind).map_or(self.start, |step| self.start + u64::from(step) * u64::from(self.desc.count))
    }
}

const VIEWS_KIND: u32 = 0;
const SAMPLERS: u32 = 1;
const SHADER_VISIBLE: u32 = 1;

#[cfg(test)]
pub(crate) fn test_view_heap() -> Box<Heap> {
    Box::new(Heap { object: Object::new(&FUNCTIONS),
        desc: HeapDesc { kind: VIEWS_KIND, count: 32, flags: SHADER_VISIBLE, nodes: 0 },
        start: 0, memory: None, host: Default::default(), pending: Default::default() })
}

/// A private, registered view heap for submission tests. Drop unregisters it.
#[cfg(test)]
pub(crate) fn registered_test_view_heap() -> Box<Heap> {
    let mut heap = test_view_heap();
    let size = heap.end();
    let memory = Memory::zeroed(size, 64).expect("test descriptor records");
    heap.start = memory.address();
    heap.memory = Some(memory);
    let at = std::ptr::from_ref::<Heap>(&heap) as usize;
    shader_heaps_change(|heaps| heaps.push((heap.start, heap.end(), at)));
    heap
}

/// Shader-visible heaps by address range, for mirroring descriptor writes:
/// start, end, heap. Changed when a heap is made or dropped, and held by
/// [`release_dynamic`] over its use of one.
static SHADER_HEAPS: std::sync::RwLock<Vec<(u64, u64, usize)>> = std::sync::RwLock::new(Vec::new());

/// [`SHADER_HEAPS`] as of its last change, for [`shader_slot`]: every
/// recording thread asks at every descriptor the title writes, and a lock's
/// count, even one only read, is a line of memory they pass between them. A
/// list is published whole and stays for the run (a reader may be in it):
/// one for each heap made or dropped, a few a run. A reader in an older
/// list may find a heap dropped since, where the lock had the drop wait for
/// it: only for a descriptor the title writes into a heap it is releasing,
/// whose callers used the heap past the lock as well.
static SHADER_HEAPS_READ: std::sync::atomic::AtomicPtr<Vec<(u64, u64, usize)>> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
static SHADER_HEAPS_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// For the long-run line (`crate::longrun`): lists of [`SHADER_HEAPS`]
/// published (each kept for the run, [`SHADER_HEAPS_READ`]) and their bytes,
/// and drops of heaps outside the list that published none
/// (`XIAOHU_SKIP_UNREGISTERED_HEAP_SNAPSHOT`).
static SHADER_HEAPS_PUBLISHED: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// (lists published, their bytes kept, unlisted drops that published none).
pub(crate) fn shader_heap_lists() -> [u64; 3] {
    SHADER_HEAPS_PUBLISHED.each_ref().map(|c| c.load(std::sync::atomic::Ordering::Relaxed))
}

/// Changes [`SHADER_HEAPS`] by `f` and publishes it.
fn shader_heaps_change(f: impl FnOnce(&mut Vec<(u64, u64, usize)>)) {
    let mut heaps = SHADER_HEAPS.write().unwrap_or_else(|e| e.into_inner());
    f(&mut heaps);
    SHADER_HEAPS_PUBLISHED[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    SHADER_HEAPS_PUBLISHED[1].fetch_add(
        (size_of::<Vec<(u64, u64, usize)>>() + heaps.len() * size_of::<(u64, u64, usize)>()) as u64,
        std::sync::atomic::Ordering::Relaxed,
    );
    let read = Box::leak(Box::new(heaps.clone()));
    SHADER_HEAPS_READ.store(read, std::sync::atomic::Ordering::Release);
    SHADER_HEAPS_GEN.fetch_add(1, std::sync::atomic::Ordering::Release);
}

/// Threads that read a slot's record, and make its host slot, for a write
/// that is not theirs ([`SlotReading`]).
static SLOT_READERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Keeps every heap [`shader_slot`] gives in memory while it lives. The title
/// keeps a heap it writes a slot of itself, but not one whose slots a
/// submission goes over (what waited for a texture's copy, a hold, a linger)
/// or a worker does: it may release the heap meanwhile. A heap that goes
/// leaves the list first, then waits for the readings that may have found it
/// ([`wait_for_slot_readers`]). No lock, as a making under one may wait for a
/// thread that wants it too: a reading never waits, and may lie in another.
struct SlotReading;

impl SlotReading {
    fn begin() -> Self {
        // (One order of all changes of this count: one behind the last look
        // of a heap's end sees the list that end published.)
        SLOT_READERS.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        SlotReading
    }
}

impl Drop for SlotReading {
    fn drop(&mut self) {
        SLOT_READERS.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// Waits until no [`SlotReading`] is there, `most` at the longest; whether
/// none was.
fn wait_for_slot_readers(most: std::time::Duration) -> bool {
    let began = std::time::Instant::now();
    // (An add of nothing, not a load: see `SlotReading::begin`.)
    while SLOT_READERS.fetch_add(0, std::sync::atomic::Ordering::AcqRel) != 0 {
        if began.elapsed() >= most {
            return false;
        }
        std::thread::yield_now();
    }
    true
}

/// Unified L1-resident TLS cache for `XIAOHU_FAST_PLACED_VIEW`:
/// combines shader-visible heap range rejection AND a 64-entry inline shape +
/// precomputed `fed_buffer_layout` cache (~8.7 KiB) in ONE TLS access, avoiding
/// 24-step `shape_hash`, global `SHAPE_PAGES` pointer chasing, and repeated
/// `fed_bytes_decode` math on every placed buffer SRV.
const PLACED_CACHE_SLOTS: usize = 64;

#[derive(Clone, Copy)]
struct PlacedShapeEntry {
    fast_hash: u64,
    shape: Shape,
    shape_n_plus_1: u32,
    fed_layout: Option<(u64, u32, u64)>,
}

const EMPTY_PLACED_ENTRY: PlacedShapeEntry = PlacedShapeEntry {
    fast_hash: 0,
    shape: (false, [0; 14], [0; 10]),
    shape_n_plus_1: 0,
    fed_layout: None,
};

struct PlacedSrvTls {
    heaps_epoch: u64,
    heaps_len: usize,
    heaps_overflow: bool,
    heaps_ranges: [(u64, u64); 8],
    shapes: [PlacedShapeEntry; PLACED_CACHE_SLOTS],
}

impl PlacedSrvTls {
    const fn new() -> Self {
        Self {
            heaps_epoch: 0,
            heaps_len: 0,
            heaps_overflow: false,
            heaps_ranges: [(0, 0); 8],
            shapes: [EMPTY_PLACED_ENTRY; PLACED_CACHE_SLOTS],
        }
    }

    #[inline]
    fn in_shader_heap(&mut self, handle: u64) -> bool {
        let epoch = SHADER_HEAPS_GEN.load(std::sync::atomic::Ordering::Acquire);
        if self.heaps_epoch != epoch {
            self.heaps_epoch = epoch;
            self.heaps_len = 0;
            self.heaps_overflow = false;
            // SAFETY: null or leaked published Vec.
            if let Some(heaps) = unsafe { SHADER_HEAPS_READ.load(std::sync::atomic::Ordering::Acquire).as_ref() } {
                if heaps.len() > self.heaps_ranges.len() {
                    self.heaps_overflow = true;
                } else {
                    for &(start, end, _) in heaps {
                        self.heaps_ranges[self.heaps_len] = (start, end);
                        self.heaps_len += 1;
                    }
                }
            }
        }
        if self.heaps_overflow {
            return shader_slot(handle).is_some();
        }
        for i in 0..self.heaps_len {
            let (s, e) = self.heaps_ranges[i];
            if handle >= s && handle < e {
                return true;
            }
        }
        false
    }
}

thread_local! {
    static PLACED_TLS: std::cell::RefCell<PlacedSrvTls> = const {
        std::cell::RefCell::new(PlacedSrvTls::new())
    };
}

/// Fast 2-lane `u64` hash over `Shape` (6 iterations per lane instead of 24
/// serial `u32` multiplies in `shape_hash`). Used only for local TLS cache
/// indexing; global `SHAPE_INDEX` still uses `shape_hash` on TLS cache misses.
#[inline]
fn fast_shape_hash_parts(unordered: bool, r: &[u32; 14], v: &[u32; 10]) -> u64 {
    const K0: u64 = 0x9E37_79B9_7F4A_7C15;
    const K1: u64 = 0xBF58_476D_1CE4_E5B9;
    let mut h0 = u64::from(unordered);
    let mut h1 = K1;
    let mut i = 0;
    while i < 14 {
        let w = u64::from(r[i]) | (u64::from(r[i + 1]) << 32);
        if (i & 2) == 0 {
            h0 = (h0 ^ w).wrapping_mul(K0);
        } else {
            h1 = (h1 ^ w).wrapping_mul(K1);
        }
        i += 2;
    }
    let mut j = 0;
    while j < 10 {
        let w = u64::from(v[j]) | (u64::from(v[j + 1]) << 32);
        if (j & 2) == 0 {
            h0 = (h0 ^ w).wrapping_mul(K0);
        } else {
            h1 = (h1 ^ w).wrapping_mul(K1);
        }
        j += 2;
    }
    let mut h = h0 ^ h1.rotate_left(27);
    h ^= h >> 30;
    h = h.wrapping_mul(0x94D0_49BB_1331_11EB);
    h ^ (h >> 31)
}

#[inline]
fn fast_shape_hash(shape: &Shape) -> u64 {
    fast_shape_hash_parts(shape.0, &shape.1, &shape.2)
}

/// Thread-local cached shader-visible heap ranges for O(1) L1-resident rejection
/// of CPU-only descriptor heap handles (`XIAOHU_FAST_PLACED_VIEW`).
#[inline]
fn in_shader_heap_fast(handle: u64) -> bool {
    PLACED_TLS.with_borrow_mut(|tls| tls.in_shader_heap(handle))
}

/// Compact 128-byte (2-cache-line) placed buffer SRV cache entry for
/// `XIAOHU_DESC_PLACED_CACHE_FAST`: hot metadata (`fast_hash`, `shape_n_plus_1`,
/// `fed_len`, `fed_offset`, `fed_width`) sits in bytes `0..32` of cache line 0
/// so tag mismatches touch only one cache line. `fed_len == 0` encodes `None`
/// (valid `fed_buffer_layout` lengths are always `> 0`).
const PLACED_FAST_SETS: usize = 128;

#[repr(C, align(64))]
#[derive(Clone, Copy)]
struct PlacedFastEntry {
    fast_hash: u64,
    shape_n_plus_1: u32,
    fed_len: u32,
    fed_offset: u64,
    fed_width: u64,
    view: [u32; 10],
    res: [u32; 14],
}

const _: () = assert!(std::mem::size_of::<PlacedFastEntry>() == 128);

const EMPTY_PLACED_FAST_ENTRY: PlacedFastEntry = PlacedFastEntry {
    fast_hash: 0,
    shape_n_plus_1: 0,
    fed_len: 0,
    fed_offset: 0,
    fed_width: 0,
    view: [0; 10],
    res: [0; 14],
};

struct PlacedSrvTlsFast {
    heaps_epoch: u64,
    heaps_min: u64,
    heaps_span: u64,
    heaps_len: u8,
    heaps_overflow: bool,
    heaps_ranges: [(u64, u64); 8],
    lru: [u8; PLACED_FAST_SETS],
    sets: Option<Box<[[PlacedFastEntry; 2]; PLACED_FAST_SETS]>>,
}

impl PlacedSrvTlsFast {
    const fn new() -> Self {
        Self {
            heaps_epoch: 0,
            heaps_min: 0,
            heaps_span: 0,
            heaps_len: 0,
            heaps_overflow: false,
            heaps_ranges: [(0, 0); 8],
            lru: [0; PLACED_FAST_SETS],
            sets: None,
        }
    }

    #[cold]
    #[inline(never)]
    fn refresh_heaps(&mut self, epoch: u64) {
        self.heaps_epoch = epoch;
        self.heaps_len = 0;
        self.heaps_overflow = false;
        self.heaps_min = u64::MAX;
        self.heaps_span = 0;
        let mut max_end = 0u64;
        // SAFETY: null or leaked published Vec.
        if let Some(heaps) = unsafe { SHADER_HEAPS_READ.load(std::sync::atomic::Ordering::Acquire).as_ref() } {
            if heaps.len() > self.heaps_ranges.len() {
                self.heaps_overflow = true;
            } else {
                for &(start, end, _) in heaps {
                    let idx = self.heaps_len as usize;
                    self.heaps_ranges[idx] = (start, end);
                    self.heaps_len += 1;
                    if start < self.heaps_min {
                        self.heaps_min = start;
                    }
                    if end > max_end {
                        max_end = end;
                    }
                }
                if self.heaps_len > 0 && max_end > self.heaps_min {
                    self.heaps_span = max_end - self.heaps_min;
                }
            }
        }
    }

    #[inline]
    fn in_shader_heap(&mut self, handle: u64) -> bool {
        let epoch = SHADER_HEAPS_GEN.load(std::sync::atomic::Ordering::Acquire);
        if self.heaps_epoch != epoch {
            self.refresh_heaps(epoch);
        }
        if !self.heaps_overflow {
            // Single-instruction bounding-box reject for CPU-only descriptor heaps.
            if handle.wrapping_sub(self.heaps_min) >= self.heaps_span {
                return false;
            }
            if self.heaps_len == 1 {
                return true;
            }
            for i in 0..self.heaps_len as usize {
                let (s, e) = self.heaps_ranges[i];
                if handle >= s && handle < e {
                    return true;
                }
            }
            return false;
        }
        shader_slot(handle).is_some()
    }

    #[inline]
    fn probe_shape(
        &mut self,
        fh: u64,
        res: &[u32; 14],
        view: &[u32; 10],
    ) -> Option<(u32, Option<(u64, u32, u64)>)> {
        let sets = self.sets.as_ref()?;
        let set_idx = (fh as usize) & (PLACED_FAST_SETS - 1);
        let pair = &sets[set_idx];
        for way in 0..2 {
            let e = &pair[way];
            if e.shape_n_plus_1 != 0 && e.fast_hash == fh && e.view == *view && e.res == *res {
                self.lru[set_idx] = (way ^ 1) as u8;
                let fed = (e.fed_len != 0).then_some((e.fed_offset, e.fed_len, e.fed_width));
                return Some((e.shape_n_plus_1 - 1, fed));
            }
        }
        None
    }

    #[cold]
    #[inline(never)]
    fn insert_shape(
        &mut self,
        fh: u64,
        res: [u32; 14],
        view: [u32; 10],
        shape_n: u32,
        fed_layout: Option<(u64, u32, u64)>,
    ) {
        let sets = self.sets.get_or_insert_with(|| {
            vec![[EMPTY_PLACED_FAST_ENTRY; 2]; PLACED_FAST_SETS]
                .into_boxed_slice()
                .try_into()
                .ok()
                .expect("exact PLACED_FAST_SETS length")
        });
        let set_idx = (fh as usize) & (PLACED_FAST_SETS - 1);
        let victim = (self.lru[set_idx] & 1) as usize;
        self.lru[set_idx] = (victim ^ 1) as u8;
        let (fed_offset, fed_len, fed_width) = fed_layout.unwrap_or((0, 0, 0));
        sets[set_idx][victim] = PlacedFastEntry {
            fast_hash: fh,
            shape_n_plus_1: shape_n + 1,
            fed_len,
            fed_offset,
            fed_width,
            view,
            res,
        };
    }
}

thread_local! {
    /// Leaf-only `UnsafeCell` TLS cache for `XIAOHU_DESC_PLACED_CACHE_FAST`
    /// (zero `RefCell` borrow-flag checks; none of its methods re-enter TLS).
    static PLACED_TLS_FAST: std::cell::UnsafeCell<PlacedSrvTlsFast> = const {
        std::cell::UnsafeCell::new(PlacedSrvTlsFast::new())
    };
}

/// Leaf `UnsafeCell` shader-heap check (`XIAOHU_DESC_PLACED_CACHE_FAST`).
#[inline]
fn in_shader_heap_fast_cell(handle: u64) -> bool {
    PLACED_TLS_FAST.with(|cell| {
        // SAFETY: `in_shader_heap` never re-enters `PLACED_TLS_FAST`.
        unsafe { (*cell.get()).in_shader_heap(handle) }
    })
}

/// 2-way set-associative compact placed-SRV + shader-heap lookup
/// (`XIAOHU_DESC_PLACED_CACHE_FAST`).
#[inline]
fn lookup_placed_srv_fast_2way(
    res: &[u32; 14],
    view: &[u32; 10],
    handle: u64,
) -> Option<(u32, Option<(u64, u32, u64)>, bool)> {
    let fh = fast_shape_hash_parts(false, res, view);
    let (hit, in_sh) = PLACED_TLS_FAST.with(|cell| {
        // SAFETY: neither `in_shader_heap` nor `probe_shape` re-enters `PLACED_TLS_FAST`.
        let tls = unsafe { &mut *cell.get() };
        let in_sh = tls.in_shader_heap(handle);
        let hit = tls.probe_shape(fh, res, view);
        (hit, in_sh)
    });
    if let Some((n, fed_layout)) = hit {
        return Some((n, fed_layout, in_sh));
    }
    lookup_placed_srv_fast_2way_miss(fh, *res, *view, in_sh)
}

#[cold]
#[inline(never)]
fn lookup_placed_srv_fast_2way_miss(
    fh: u64,
    res: [u32; 14],
    view: [u32; 10],
    in_sh: bool,
) -> Option<(u32, Option<(u64, u32, u64)>, bool)> {
    let shape: Shape = (false, res, view);
    let h = shape_hash(&shape);
    let n = match shape_indexed(&shape, h) {
        Ok(n) => n,
        Err(_) => VIEWS.lock().unwrap_or_else(|e| e.into_inner()).shape(shape, h)?,
    };
    let fed_layout = host::fed_buffer_layout(&res, &view);
    PLACED_TLS_FAST.with(|cell| {
        // SAFETY: `insert_shape` never re-enters `PLACED_TLS_FAST`.
        unsafe { (*cell.get()).insert_shape(fh, res, view, n, fed_layout) };
    });
    Some((n, fed_layout, in_sh))
}

/// The shader-visible heap holding `handle`, and the descriptor's index.
fn shader_slot<'a>(handle: u64) -> Option<(&'a Heap, u32)> {
    // SAFETY: null, or a list published for the run.
    let heaps = unsafe { SHADER_HEAPS_READ.load(std::sync::atomic::Ordering::Acquire).as_ref() }?;
    let &(_, _, at) = heaps
        .iter()
        .find(|&&(start, end, _)| (start..end).contains(&handle))?;
    // SAFETY: a heap is in the list until it is dropped, and the title
    // writes no descriptor into a heap it is releasing ([`SHADER_HEAPS_READ`]).
    let heap = unsafe { &*(at as *const Heap) };
    Some((heap, heap.index(handle)?))
}

/// Makes the host descriptor for what the title wrote at `handle`, if it
/// is in a shader-visible heap.
fn mirror(handle: u64, by: host::By) {
    let Some((heap, index)) = shader_slot(handle) else {
        return;
    };
    // The host heap is there (it is published once, after the writes that
    // waited were replayed, [`Heap::host`]): nothing waits, and the lock
    // over the waiting writes is not taken.
    if let Some(host) = heap.host.get() {
        host.mirror_by_discard(index, handle, by);
        return;
    }
    let mut pending = heap.pending.lock().unwrap_or_else(|e| e.into_inner());
    match heap.host.get() {
        None => pending.queue(index),
        Some(host) => {
            drop(pending);
            host.mirror_by_discard(index, handle, by);
        }
    }
}

/// Makes the host slot for the record at `handle` now, inside a
/// submission's drain (`crate::texevents`: after the copy of what it shows
/// is submitted, or once a slot held on what it showed may show it, or its
/// hold ended), or, on the thread that does it, as `crate::slotfree` gives
/// a freed slot back to the title's pool
/// (`crate::texevents::slot_returning`: its record names no view, and the
/// slot is made null).
///
/// Always remakes unconditionally (`remake_now`): with placed view padding
/// normalized (`shape_of`), a newly placed streamed texture written via
/// [`event_record`] (or a due flip) can carry the exact same record key as a
/// released texture still lingering in the slot, so `mirror` would treat it as
/// unchanged and let `unmake_shown` null the slot to black once the linger
/// expires.
pub(crate) fn mirror_now(handle: u64) {
    let _reading = SlotReading::begin();
    let _ = crate::texevents::take_filled_remake(handle);
    remake_now(handle, host::By::Drain);
}

/// Makes the host slot for the record at `handle` ahead of the submission's
/// drain that would, on the slot-upkeep worker ([`upkeep`]), if it can be made
/// now ([`host::By::Ahead`]). Whether it was made; one that was not is as it
/// was. A handle in no heap, as one whose heap the title dropped since, and a
/// heap whose host heap is not there yet are left too.
///
/// Holds [`SHADER_HEAPS`] (read) through the source-record read and slot
/// reservation (`begin_make_ahead`) so `Heap::drop` cannot free the source
/// descriptor memory before `read_record` completes, then releases both
/// [`SHADER_HEAPS`] and the slot stripe before any host D3D12 call or wait.
fn make_ahead(handle: u64) -> bool {
    let work = loop {
        let step = {
            let _live = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
            let Some((heap, index)) = shader_slot(handle) else {
                return false;
            };
            let Some(host) = heap.host.get() else {
                return false;
            };
            host.begin_make_ahead(index, handle)
        };
        match step {
            host::BeginAhead::Skip => return false,
            host::BeginAhead::Wait(host, wait) => host.wait_ahead(wait),
            host::BeginAhead::Ready(work) => break work,
        }
    };
    work.finish().is_some()
}

/// Worker-side returning-slot cleanup (`crate::slotfree::send_landed`): ends
/// any buffer-slot hold and reads/reserves the cleared slot under
/// [`SHADER_HEAPS`] (read) + `made_locks`, then drops both locks before any
/// host D3D12 null-view write or wait.
pub(crate) fn clear_returning_slot_alive(handle: u64, had_freed_hold: bool) {
    let work = loop {
        let step = {
            let _live = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
            let Some((heap, index)) = shader_slot(handle) else {
                return;
            };
            let Some(host) = heap.host.get() else {
                return;
            };
            host.buffer_slot_returning(index);
            if !had_freed_hold && !host.keeps(index) {
                return;
            }
            host.begin_clear_returning_ahead(index, handle)
        };
        match step {
            host::BeginReturning::Done => return,
            host::BeginReturning::Wait(host, wait) => host.wait_ahead(wait),
            host::BeginReturning::Clear(work) => break work,
            host::BeginReturning::MakeAhead(work) => {
                let _ = work.finish();
                return;
            }
        }
    };
    work.finish();
}

/// A submission has finished, or a freed slot became ready with none
/// finishing: wakes the slot-upkeep worker ([`upkeep`]) if a slot is held for
/// a texture's copy or waits to go back to the title's pool. Takes no lock,
/// waits for nothing and does none of that work here: the relay calls it, and
/// the title's fences wait behind the relay.
pub(crate) fn wake_slot_upkeep_after_landing() {
    if crate::texevents::any_held() || crate::slotfree::any_waiting() {
        upkeep::landed();
    }
}

/// Whether the slot-upkeep worker runs ([`upkeep`]): without it
/// `crate::slotfree` leaves nothing to it.
pub(crate) fn slot_upkeep_serving() -> bool {
    upkeep::serving()
}

/// The slot-upkeep worker: one thread that makes title slots of streamed
/// textures ahead of the submitting thread's drain, and gives freed slots back
/// to the title's pool.
///
/// It is told of two things ([`upkeep::post`]): a slot's record was written
/// ([`event_record`]), and a submission landed
/// ([`wake_slot_upkeep_after_landing`]), upon which a slot held for a
/// texture's copy may show it (`crate::texevents::held_copied`) and a freed one
/// may go back (`crate::slotfree::send_landed`). It is never waited for, and
/// what it does not come to, or may not do yet, is done as without it: the
/// drain (`Host::texture_send`) goes over every written and every held slot,
/// and finds those made here made.
///
/// Lock order: [`SHADER_HEAPS`] (read) -> `made_locks[stripe]` -> registry ->
/// holds -> `AheadSlot::state` (leaf). [`SHADER_HEAPS`] (read) pins the source
/// heap memory through `read_record` and slot reservation, and both
/// [`SHADER_HEAPS`] and `made_locks[stripe]` are released before any host D3D12
/// call or condvar wait; only `made_locks[stripe]` is re-acquired briefly to
/// publish while `Arc<HostHeap>` pins the destination descriptor heap.
/// [`upkeep::HANDED`]'s lock is held over none of them.
mod upkeep {
    use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};
    use std::sync::{Mutex, OnceLock};
    use std::thread::Thread;

    /// Slots handed over ([`written`]).
    pub(super) const WRITTEN: u32 = 1;
    /// A submission landed ([`landed`]).
    pub(super) const LANDED: u32 = 2;
    /// The worker sleeps, or is about to: the one that posts next wakes it.
    pub(super) const ASLEEP: u32 = 4;

    /// The word the worker and those that post to it share, abstracted so
    /// `loom` can model [`post`] and [`next`].
    pub(super) trait Word {
        /// Adds `what`; the word as it was.
        fn post(&self, what: u32) -> u32;
        /// Empties the word; the word as it was.
        fn take(&self) -> u32;
        /// Marks an empty word [`ASLEEP`]; false if it was not empty.
        fn lie_down(&self) -> bool;
        /// Whether nothing was posted since [`Word::lie_down`].
        fn sleeps(&self) -> bool;
    }

    impl Word for AtomicU32 {
        fn post(&self, what: u32) -> u32 {
            // Release: pairs with the Acquire swap in `take`, so the round
            // that takes the post sees what it was posted for.
            self.fetch_or(what, Release)
        }

        fn take(&self) -> u32 {
            // Acquire: pairs with the Release in `post`.
            self.swap(0, Acquire)
        }

        fn lie_down(&self) -> bool {
            // Relaxed: carries no data. One word's changes have one order, so
            // a post comes before this, which then fails, or after it and
            // finds the mark.
            self.compare_exchange(0, ASLEEP, Relaxed, Relaxed).is_ok()
        }

        fn sleeps(&self) -> bool {
            // Relaxed: `take` follows for what was posted. A stale look only
            // parks again, and the post's wake-up ends that at once.
            self.load(Relaxed) == ASLEEP
        }
    }

    /// Posts `what` and, if the worker sleeps with nothing posted yet, has
    /// `wake` wake it: one wake-up for all that is posted while it is awake or
    /// on its way up.
    pub(super) fn post(word: &impl Word, what: u32, wake: impl FnOnce()) {
        if word.post(what) == ASLEEP {
            wake();
        }
    }

    /// Waits until something is posted and takes it. `park` returns after a
    /// wake-up made since its last return, or for no reason.
    pub(super) fn next(word: &impl Word, mut park: impl FnMut()) -> u32 {
        loop {
            let posted = word.take() & !ASLEEP;
            if posted != 0 {
                return posted;
            }
            if word.lie_down() {
                while word.sleeps() {
                    park();
                }
            }
        }
    }

    /// Slots handed over at most between two rounds of the worker; one past
    /// them is left to the drain.
    pub(super) const PLACES: usize = 4096;

    /// The slots written since the worker last took them, and how many were
    /// handed over and turned away since the last line.
    pub(super) struct Handed {
        slots: Vec<u64>,
        pub(super) taken_in: u64,
        pub(super) no_place: u64,
    }

    impl Handed {
        pub(super) const fn new() -> Self {
            Self { slots: Vec::new(), taken_in: 0, no_place: 0 }
        }

        /// Takes `handle` in, or counts it as turned away when full.
        pub(super) fn push(&mut self, handle: u64) -> bool {
            if self.slots.len() >= PLACES {
                self.no_place += 1;
                return false;
            }
            self.slots.push(handle);
            self.taken_in += 1;
            true
        }

        /// Swaps the slots out into `into`, emptied first, whose memory takes
        /// the next ones.
        pub(super) fn take(&mut self, into: &mut Vec<u64>) {
            into.clear();
            std::mem::swap(&mut self.slots, into);
        }
    }

    static HANDED: Mutex<Handed> = Mutex::new(Handed::new());

    /// A cache line of its own: every recording thread posts to the word, and
    /// nothing read on their paths is to share its line.
    #[repr(align(128))]
    struct Line(AtomicU32);
    static WORD: Line = Line(AtomicU32::new(0));

    /// The worker, started by the first slot handed over; `None` in it if it
    /// could not be started.
    static WORKER: OnceLock<Option<Thread>> = OnceLock::new();
    /// Whether the worker's loop runs. Relaxed throughout: a hint that carries
    /// no data, for who does work either thread may do.
    static SERVING: AtomicBool = AtomicBool::new(false);

    /// Slots the worker made since the last line: written ones, and held ones
    /// after a landing.
    static MADE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

    /// Opt-in gate for the slot-upkeep worker thread (`XIAOHU_SLOT_UPKEEP=1`, default OFF).
    fn enabled() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| xiaohu_core::switch::on_either("XIAOHU_SLOT_UPKEEP", "VICTORY_SLOT_UPKEEP"))
    }

    pub(super) fn serving() -> bool {
        SERVING.load(Relaxed)
    }

    /// The record at `handle`, in a heap with a host heap, was written: hands
    /// its slot to the worker.
    pub(super) fn written(handle: u64) {
        if !enabled() {
            return;
        }
        let worker = WORKER.get_or_init(|| {
            HANDED.lock().unwrap_or_else(|e| e.into_inner()).slots.reserve(PLACES);
            match std::thread::Builder::new().name("xiaohu-slot-upkeep".into()).spawn(serve) {
                Ok(worker) => Some(worker.thread().clone()),
                Err(error) => {
                    tracing::warn!(
                        "slot upkeep: the worker thread did not start ({error}); the submitting thread does its work \
                         (said once)"
                    );
                    None
                }
            }
        });
        let Some(worker) = worker else { return };
        if HANDED.lock().unwrap_or_else(|e| e.into_inner()).push(handle) {
            post(&WORD.0, WRITTEN, || worker.unpark());
        }
    }

    /// The landings passed on by [`landed`], for the test of which are.
    #[cfg(test)]
    pub(super) static LANDINGS: AtomicU64 = AtomicU64::new(0);

    /// Posts a landing to the worker, if there is one: a landing starts none.
    pub(super) fn landed() {
        #[cfg(test)]
        LANDINGS.fetch_add(1, Relaxed);
        if let Some(Some(worker)) = WORKER.get() {
            post(&WORD.0, LANDED, || worker.unpark());
        }
    }

    /// The worker's life.
    fn serve() {
        /// Says the loop has ended, also when a panic ends it.
        struct Serving;
        impl Drop for Serving {
            fn drop(&mut self) {
                SERVING.store(false, Relaxed);
            }
        }
        crate::host::frame_thread();
        SERVING.store(true, Relaxed);
        let _serving = Serving;
        let mut slots = Vec::with_capacity(PLACES);
        loop {
            round(next(&WORD.0, std::thread::park), &mut slots);
        }
    }

    /// Does what was `posted`, with `slots` as room. The freed slots go last:
    /// nothing waits for them.
    fn round(posted: u32, slots: &mut Vec<u64>) {
        let _zone = xiaohu_tracy::zone_fine!("views: a round of the slot-upkeep worker");
        let make = |slots: &[u64], made: &AtomicU64| {
            let n = slots.iter().filter(|&&handle| super::make_ahead(handle)).count();
            made.fetch_add(n as u64, Relaxed);
        };
        if posted & LANDED != 0 {
            crate::texevents::held_copied(slots);
            make(slots, &MADE[1]);
        }
        if posted & WRITTEN != 0 {
            HANDED.lock().unwrap_or_else(|e| e.into_inner()).take(slots);
            make(slots, &MADE[0]);
        }
        if posted & LANDED != 0 {
            crate::slotfree::send_landed();
        }
    }

    /// The worker's part of [`super::fill_line`]: what it did since the last
    /// one. `None` before its first slot.
    pub(super) fn line() -> Option<String> {
        WORKER.get()?;
        let [taken_in, no_place] = {
            let mut handed = HANDED.lock().unwrap_or_else(|e| e.into_inner());
            [std::mem::take(&mut handed.taken_in), std::mem::take(&mut handed.no_place)]
        };
        let made = MADE.each_ref().map(|made| made.swap(0, Relaxed));
        Some(text(taken_in, no_place, made, crate::slotfree::take_pushed_at_submit()))
    }

    /// The text of [`line`].
    pub(super) fn text(taken_in: u64, no_place: u64, [written, held]: [u64; 2], pushed_at_submit: u64) -> String {
        format!(
            "slot upkeep since the last line: {taken_in} written slots handed to the worker, {written} of them made \
             ahead of the drain; {held} held slots made after a landing; left to the submitting thread: {no_place} \
             written slots past the queue's {PLACES} places, {pushed_at_submit} freed slots pushed late"
        )
    }
}

/// The title is about to give the view slot at `handle` back to its pool
/// of single views (`desc_view_pool_free`), which has not run yet: what the
/// slot showed of the texture registry is over (`crate::texevents`
/// `slot_freed`), told before the free because the pool gives the slot to
/// the next view made on any thread. While `crate::slotfree` holds frees
/// back from the pool, a slot holding a buffer view keeps it until the
/// slot goes back ([`view_slot_returning`]; `host::HostHeap::buffer_slot_freeing`).
///
/// All of it is one step to the makings of the slot, with the record's end
/// (`XIAOHU_SLOT_FREE_APART`): a making (a draw's, the drain's) that has read
/// the record before the free would else put its view in the host slot after
/// it, and one that reads the record between the hold and the record's end
/// takes it for the title's next view and ends the hold. Either changes the
/// slot under lists in flight that pick it by an index.
pub fn view_slot_freeing(handle: u64) {
    if crate::perf_flags::slot_free_apart() {
        let Some((heap, index)) = shader_slot(handle) else { return record_ends(handle) };
        let hold = crate::slotfree::active();
        if let Some(host) = heap.host.get() {
            return free_apart(host, index, handle, hold);
        }
        // As [`apart_from_makings`]: with no host heap yet, the record ends
        // under the lock its making replays the slots under; one made
        // meanwhile may hold the slot's buffer view.
        let pending = heap.pending.lock().unwrap_or_else(|e| e.into_inner());
        match heap.host.get() {
            Some(host) => {
                drop(pending);
                free_apart(host, index, handle, hold);
            }
            None => record_ends(handle),
        }
        return;
    }
    crate::texevents::slot_freed(handle);
    if crate::slotfree::active()
        && let Some((heap, index)) = shader_slot(handle)
        && let Some(host) = heap.host_after_replay()
    {
        host.buffer_slot_freeing(index);
    }
}

/// The free of the slot at `handle`, slot `index` of `host`, apart from every
/// making of it. `hold`: a slot holding a buffer view keeps it too.
fn free_apart(host: &host::HostHeap, index: u32, handle: u64, hold: bool) {
    host.slot_freeing(index, hold, || record_ends(handle));
}

/// The record at `handle` ends, and with it what the slot is to the registry,
/// but for what it shows (`crate::texevents::freed_held`).
fn record_ends(handle: u64) {
    crate::slotfree::names_no_view(handle);
    crate::texevents::slot_freed(handle);
}

/// The title gave the view slot at `handle` back to its pool of single
/// views (`desc_view_pool_free`), with no device call, and the first word
/// of the slot's record, where our tag is, was cleared for it
/// (`crate::slotfree`, which holds the slot back from the pool and lets the
/// title's function store the free list's link there later). The record
/// names no view from there on ([`view`]), and this is the only word of
/// it: what keeps, from pass to pass, what a slot
/// holding a buffer view reads (`crate::draw`'s pass over the buffer views
/// shaders pick by index) is told the slot changed, at once or, for a slot
/// held back from the pool ([`view_slot_freeing`]), when it goes back.
pub fn view_slot_freed(handle: u64) {
    if let Some((heap, index)) = shader_slot(handle)
        && let Some(host) = heap.host_after_replay()
    {
        host.buffer_slot_freed(index);
    }
}

/// `crate::slotfree` is about to give the view slot at `handle` back to
/// the title's pool: a host slot that still holds a host resource is made
/// from its record, which names no view (null), and lets the resource go.
/// The lists that could pick the slot by an index have run by then, which
/// is all the slot held the resource for, and no view is written in it
/// until the pool has it again. A slot that showed a texture of
/// `crate::texevents`' registry was made so just before
/// (`crate::texevents::slot_returning`); this is for every other: without
/// it a slot that showed a texture object held it until the pool handed the
/// slot out again. The title releases every render-size target at a change
/// of its settings and makes the new ones while the old slots still wait
/// here, so in other slots, and the old targets' memory stayed. A buffer
/// view slot's hold ends first (`host::HostHeap::buffer_slot_returning`), so
/// the making finds it over, and the next pass over the buffer views picked
/// by index finds the slot changed.
pub(crate) fn view_slot_returning(handle: u64) {
    let _reading = SlotReading::begin();
    if let Some((heap, index)) = shader_slot(handle)
        && let Some(host) = heap.host_after_replay()
    {
        host.buffer_slot_returning(index);
        if host.keeps(index) {
            let _ = crate::texevents::take_filled_remake(handle);
            mirror(handle, host::By::Drain);
        }
    }
}

/// Makes the host slot for the record at `handle` again, whatever it was
/// made from (`crate::rt`: a structure view whose top level was built
/// since; a submission's drain: a slot that shows a loaded handle whose
/// levels it sent), as `by` makes it. The callers are not the threads that
/// write the record ([`host::HostHeap::remake_apart`]).
pub(crate) fn remake(handle: u64, by: host::By) {
    let _reading = SlotReading::begin();
    if matches!(by, host::By::Drain) && crate::texevents::take_mip_creation_mirror(handle) {
        mirror(handle, host::By::Drain);
        return;
    }
    remake_with(handle, |host, index| host.remake_apart(index, handle, by));
}

fn remake_now(handle: u64, by: host::By) {
    remake_with(handle, |host, index| host.remake(index, handle, by));
}

/// Runs `make` for the host slot behind `handle`, or leaves the slot to the
/// making of its host heap.
fn remake_with(handle: u64, make: impl FnOnce(&host::HostHeap, u32)) {
    let Some((heap, index)) = shader_slot(handle) else {
        return;
    };
    if let Some(host) = heap.host.get() {
        make(host, index);
        return;
    }
    let mut pending = heap.pending.lock().unwrap_or_else(|e| e.into_inner());
    match heap.host.get() {
        None => pending.queue(index),
        Some(host) => {
            drop(pending);
            make(host, index);
        }
    }
}

/// After settling, recheck only queued slots in still-live heaps. The
/// registry pins their record storage through the stripe-protected make.
pub(crate) fn rebind_pending(fresh: &mut host::Refreshes) {
    let live = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    for &(_, _, at) in live.iter() {
        // SAFETY: dropping a registered heap must first take the write lock.
        let heap = unsafe { &*(at as *const Heap) };
        if let Some(host) = heap.host.get() {
            host.rebind_pending(heap, fresh);
        }
    }
}

/// The view slots, as (title heap, index), that show a resource placed in
/// one of `heaps`, by address those of replaced layouts of the title's alias
/// pool (`crate::poolheap`), which their records do not name any more. The
/// title releases the resources before it places the pool again, and writes
/// its views into other slots; a slot it neither frees nor writes goes on
/// showing one.
pub(crate) fn slots_placed_in(heaps: &[usize]) -> Vec<(usize, u32)> {
    let live = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    let mut slots = Vec::new();
    for &(start, _, at) in live.iter() {
        // SAFETY: registered heaps are live (removed when dropped, which
        // waits for the lock held here).
        let heap = unsafe { &*(at as *const Heap) };
        if let (Some(host), Some(step)) = (heap.host.get(), increment(heap.desc.kind)) {
            let there = host.slots_placed_in(heaps, |index| start + u64::from(index) * u64::from(step));
            slots.extend(there.into_iter().map(|index| (at, index)));
        }
    }
    slots
}

/// Makes each of `slots` ([`slots_placed_in`]) again from its record, as a
/// placed buffer view with its new backing, or null if the record names
/// no view, one that has ended, or a texture, whose view is made by what
/// reads the slot next. One made again
/// since it was found is left.
/// How many let go of a resource in each of `heaps`. No submission in flight
/// may read the slots.
pub(crate) fn remake_placed_in(slots: &[(usize, u32)], heaps: &[usize], fresh: &mut host::Refreshes) -> Vec<usize> {
    let live = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    let mut let_go = vec![0; heaps.len()];
    for &(at, index) in slots {
        if !live.iter().any(|h| h.2 == at) {
            continue;
        }
        // SAFETY: as in `slots_placed_in`.
        let heap = unsafe { &*(at as *const Heap) };
        if let (Some(host), Some(handle)) = (heap.host.get(), heap.handle(index))
            && let Some(which) = host.remake_placed_in(index, handle, heaps, fresh)
        {
            let_go[which] += 1;
        }
    }
    let_go
}

/// The title address of the top level that the structure view at `handle`
/// names, if a shader-visible heap holds one there.
pub(crate) fn structure_view_at(handle: u64) -> Option<u64> {
    let _reading = SlotReading::begin();
    shader_slot(handle)?;
    view(handle).as_ref().and_then(structure_address)
}

/// The title address of the top level a structure view (a shader view of
/// dimension 11, `D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE`)
/// names: description words 4 and 5.
pub(crate) fn structure_address(view: &View) -> Option<u64> {
    match view {
        View::Shader(_, Some(d)) if d[1] == 11 => Some(u64::from(d[4]) | u64::from(d[5]) << 32),
        _ => None,
    }
}

/// Makes the host slot behind `handle` null if it shows `texture`, a
/// texture whose memory the title released, at the end of the slot's
/// linger (`crate::texevents::lingered`), and the linger is still over
/// (`host::HostHeap::unmake_shown`). True if it did.
pub(crate) fn unmake_shown(handle: u64, texture: &windows::Win32::Graphics::Direct3D12::ID3D12Resource) -> bool {
    let _reading = SlotReading::begin();
    let Some((heap, index)) = shader_slot(handle) else {
        return false;
    };
    match heap.host.get() {
        Some(host) => host.unmake_shown(index, handle, texture),
        None => false,
    }
}

/// Gives back dynamic slots of the host heap behind the title heap at
/// `heap`, if that heap still exists.
pub(crate) fn release_dynamic(heap: usize, first: u32, n: u32) {
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    if heaps.iter().any(|&(_, _, h)| h == heap)
        // SAFETY: registered heaps are live (removed when dropped).
        && let Some(host) = unsafe { &*(heap as *const Heap) }.host.get()
    {
        host.release(first, n);
    }
}

/// Gives back a slice of `(heap, first, n)` dynamic slot ranges with a single
/// `SHADER_HEAPS` read lock and one `HostHeap::release_batch_opt` per distinct
/// live heap (`XIAOHU_STATE_CLEAR_FAST`, `XIAOHU_RAW_AT_LIST_HELD`).
pub(crate) fn release_dynamic_batch_opt(entries: &[(usize, u32, u32)], drain_kept: bool) {
    if entries.is_empty() {
        return;
    }
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    let first_heap = entries[0].0;
    if entries.iter().all(|&(h, _, _)| h == first_heap) {
        if heaps.iter().any(|&(_, _, h)| h == first_heap)
            // SAFETY: registered heaps are live while `SHADER_HEAPS` read lock is held.
            && let Some(host) = unsafe { &*(first_heap as *const Heap) }.host.get()
        {
            host.release_batch_opt(entries.iter().map(|&(_, first, n)| (first, n)), drain_kept);
        }
        return;
    }
    let mut distinct: Vec<usize> = Vec::with_capacity(4);
    for &(h, _, _) in entries {
        if !distinct.contains(&h) {
            distinct.push(h);
        }
    }
    for target in distinct {
        if heaps.iter().any(|&(_, _, h)| h == target)
            // SAFETY: registered heaps are live while `SHADER_HEAPS` read lock is held.
            && let Some(host) = unsafe { &*(target as *const Heap) }.host.get()
        {
            host.release_batch_opt(
                entries
                    .iter()
                    .filter(|&&(h, _, _)| h == target)
                    .map(|&(_, first, n)| (first, n)),
                drain_kept,
            );
        }
    }
}

/// Clears or remakes title descriptor slots in all live shader-visible view
/// heaps whose `kept` resource belongs to a retired alias pool in `retired`.
/// Submissions in the air may read those slots: only what
/// `XIAOHU_POOL_RETIRE_BY_LOOK=0` asks for (`crate::poolheap::sweep_retired`).
/// Returns `(nulled, remade)`.
pub(crate) fn retire_pool_slots(retired: &[u64]) -> (usize, usize) {
    if retired.is_empty() {
        return (0, 0);
    }
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    let (mut nulled, mut remade) = (0usize, 0usize);
    for &(_, _, at) in heaps.iter() {
        // SAFETY: registered heaps are live while `SHADER_HEAPS` read lock is held
        // (`Heap::drop` removes itself under `SHADER_HEAPS` write lock).
        let heap = unsafe { &*(at as *const Heap) };
        if heap.samplers() {
            continue;
        }
        let Some((start, step, _)) = heap.layout() else {
            continue;
        };
        if let Some(host) = heap.host.get() {
            let (n, r) = host.retire_pool_slots(retired, start, step);
            nulled += n;
            remade += r;
        }
    }
    (nulled, remade)
}

/// Counts title descriptor slots across all live shader-visible view heaps
/// whose `kept` resource belongs to an alias pool not in `active`.
pub(crate) fn count_retired_pool_slots(active: &[u64]) -> usize {
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    let mut total = 0usize;
    for &(_, _, at) in heaps.iter() {
        // SAFETY: registered heaps are live while `SHADER_HEAPS` read lock is held.
        let heap = unsafe { &*(at as *const Heap) };
        if heap.samplers() {
            continue;
        }
        if let Some(host) = heap.host.get() {
            total += host.count_retired_pool_slots(active);
        }
    }
    total
}

impl Drop for Heap {
    fn drop(&mut self) {
        let at = std::ptr::from_ref::<Heap>(self) as usize;
        // Only visible view and sampler heaps are registered. Publishing an
        // unchanged list permanently allocates another reader snapshot.
        if self.desc.shader_visible() || !crate::perf_flags::skip_unregistered_heap_snapshot() {
            shader_heaps_change(|heaps| heaps.retain(|&(_, _, h)| h != at));
            // Out of the list: no reading finds it from here on. One that did
            // may still read its records. (Bounded, so that nothing a making
            // waits for can hold the title here for good.)
            if !wait_for_slot_readers(std::time::Duration::from_secs(2)) {
                tracing::warn!("a view heap ends while one of its slots may still be made: waited 2 s");
            }
        } else {
            SHADER_HEAPS_PUBLISHED[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        // Both caches are keyed by the HostHeap's address, which a later
        // Box<Heap> may reuse. Drop them before this heap's fields go.
        if let Some(host) = self.host.get() {
            crate::draw::forget_heap(host);
            crate::memory::forget_heap(host);
        }
        // The host heap is let go only once the submissions running now have
        // finished (`crate::host::retire`). A list keeps the host's heap
        // object, but its shaders index the slots directly, and nothing tells
        // which: what only the slots hold (`host::HostHeap`'s `kept`) may be
        // read until then.
        if let Some(host) = self.host.take() {
            crate::host::retire(host);
        }
    }
}

/// Bytes per descriptor, by heap type (views, samplers, render targets,
/// depth).
fn increment(kind: u32) -> Option<u32> {
    [32, 16, 128, 128].get(kind as usize).copied()
}

/// Device method.
pub(crate) extern "system" fn increment_size(_: This, kind: u32) -> u32 {
    increment(kind).unwrap_or(0)
}

/// What our render target views hold: the resource and the view
/// description, turned into a host view when a command uses them.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct RtvRecord {
    tag: u32,
    described: u32,
    pub(crate) resource: This,
    desc: [u32; 6],
}
// SAFETY: plain words; `resource` is a title object's address, never
// followed through the record itself (a draw state keeps the records of
// the targets it set, and spare states are shared between threads).
unsafe impl Send for RtvRecord {}
const RTV_TAG: u32 = u32::from_le_bytes(*b"vRTV");
const _: () = assert!(size_of::<RtvRecord>() <= 112);

impl RtvRecord {
    /// Diagnostics: the resource viewed and the description's words (none: the resource's own).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn words(&self) -> String {
        if self.described == 0 { format!("{:?}", self.resource) } else { format!("{:?} {:?}", self.resource, self.desc) }
    }
    /// The view description in the host's type (the same layout).
    pub(crate) fn desc(
        &self,
    ) -> Option<windows::Win32::Graphics::Direct3D12::D3D12_RENDER_TARGET_VIEW_DESC> {
        const TEXTURE_2D: u32 = 4;
        self.host_desc(TEXTURE_2D)
    }

    /// The depth view description in the host's type (the same layout).
    pub(crate) fn depth_desc(
        &self,
    ) -> Option<windows::Win32::Graphics::Direct3D12::D3D12_DEPTH_STENCIL_VIEW_DESC> {
        const TEXTURE_2D: u32 = 3;
        self.host_desc(TEXTURE_2D)
    }

    /// The description words as a host type, the format as the host has it.
    /// Without one, a typeless host copy gets a 2D view (`dimension`) in
    /// the title's format, which the host needs spelled out.
    fn host_desc<T>(&self, dimension: u32) -> Option<T> {
        assert!(size_of::<T>() <= size_of::<[u32; 6]>());
        let mut words = if self.described != 0 {
            self.desc
        } else {
            [
                crate::resource::view_format(self.resource)?,
                dimension,
                0,
                0,
                0,
                0,
            ]
        };
        // A target or depth view: of a target, in its stand-in format.
        words[0] = crate::resource::target_format(crate::resource::pc_format(words[0]));
        words[0] = crate::resource::depth_format(words[0]);
        // SAFETY: both host view descriptions are 24 bytes in this layout.
        Some(unsafe { (&raw const words).cast::<T>().read_unaligned() })
    }
}

/// Device method: records the view at `handle` (descriptor memory).
pub(crate) extern "system" fn create_rtv(
    _: This,
    resource: This,
    desc: *const [u32; 6],
    handle: u64,
) {
    if handle == 0 {
        return;
    }
    // SAFETY: the title passes a description or null.
    let described = unsafe { desc.as_ref() };
    let record = RtvRecord {
        tag: RTV_TAG,
        described: u32::from(described.is_some()),
        resource,
        desc: described.copied().unwrap_or_default(),
    };
    // SAFETY: the handle is a descriptor slot, at least 112 bytes.
    unsafe { (handle as *mut RtvRecord).write_unaligned(record) };
}

/// Device method: a depth view, recorded as render target views are.
pub(crate) extern "system" fn create_dsv(
    this: This,
    resource: This,
    desc: *const [u32; 6],
    handle: u64,
) {
    create_rtv(this, resource, desc, handle);
    if handle != 0 {
        // SAFETY: just written by `create_rtv`.
        unsafe { (handle as *mut u32).write_unaligned(DSV_TAG) };
    }
}
const DSV_TAG: u32 = u32::from_le_bytes(*b"vDSV");

/// A shader view or sampler as the title described it (descriptions in the
/// host's layout, kept as words), for the host to build its own from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum View {
    /// Constant buffer: GPU address and size.
    Constant(u64, u32),
    /// Shader resource: resource, description (none: the resource's own).
    Shader(usize, Option<[u32; 10]>),
    /// Unordered access: resource, counter resource, description.
    Unordered(usize, usize, Option<[u32; 10]>),
    Sampler([u32; 13]),
    /// The console's own sampler description: flags, filters per axis,
    /// addressing, LOD and anisotropy settings, border color, then
    /// console-only tuning words.
    ConsoleSampler([u32; 27]),
    /// A view of memory without a resource object: whether it is unordered
    /// access, the resource description, then the view's (the plain one
    /// followed by the memory address and console fields).
    Placed(bool, [u32; 14], [u32; 16]),
}

impl View {
    /// Whether the view reads buffer memory (constant buffers, buffer views
    /// of resources or of memory): such views get host slots only for
    /// draws. So does an unordered-access view of a texture the title
    /// placed, which gets no host view on any path (`host::make`).
    pub(crate) fn is_buffer(&self) -> bool {
        const BUFFER: u32 = 1;
        match self {
            // A shader view of a texture the title placed has its host
            // texture whenever its record is there: the registry's
            // (`crate::texevents`), or the texture of the object at its
            // memory (`host::placed_texture`), whose bytes come at that
            // object's statements or from the card. Its slot is made at
            // the write.
            View::Placed(unordered, resource, _) => *unordered || resource[0] == BUFFER,
            View::Constant(..) => true,
            View::Shader(r, _) | View::Unordered(r, _, _) => {
                crate::resource::buffer_bytes(*r as This).is_some()
            }
            View::Sampler(_) | View::ConsoleSampler(_) => false,
        }
    }
}

/// Every distinct view in use; a descriptor holds a tag, an index into it
/// and the entry's generation, which survive titles copying descriptors as
/// bytes. A view of a resource lives as long as the resource: when the
/// title releases it, its entries are freed for reuse under a new
/// generation, so descriptors (and host slots made from them) naming the
/// old one go stale instead of naming whatever is made at the same address
/// next.
///
/// Views without a resource object have nothing that releases them, and a
/// title copies descriptors as bytes, so nothing says when the last
/// descriptor naming an entry is gone: such entries were kept for the run.
/// The title writes some 14,000 constant buffer views a frame,
/// each at the address its constants have that frame: 2,450,139 entries
/// after four minutes of play, 1,047 MB with the index, and 11,000 more
/// every second. So the two kinds that carry an address are not
/// entries any more: their records name them whole ([`constant_words`],
/// [`placed_words`]), and the table holds only what is bounded: views of
/// resource objects (freed with the resource), samplers (as many as there
/// are sampler states), and the shapes of placed views (their descriptions
/// without the address: as many as the title has kinds of textures and
/// sizes of buffers, however often it moves them).
struct Views {
    /// Each entry's view and generation.
    list: Vec<(View, u32)>,
    index: std::collections::BTreeMap<View, u32>,
    /// Entries naming each resource.
    by_resource: std::collections::BTreeMap<usize, Vec<u32>>,
    free: Vec<u32>,
    /// Table entries of views with no resource, oldest first
    /// ([`Views::entry`]). A placed view that no longer fits in a record
    /// becomes one of these, and nothing else ever frees it.
    ownerless: std::collections::VecDeque<(u32, u32)>,
    /// One bit an entry: an entry of [`Views::ownerless`] asked for again
    /// since it was queued or last passed over ([`Views::entry_kept`]).
    asked_again: Vec<u64>,
    /// How many shapes of views of placed memory there are
    /// ([`SHAPE_PAGES`]; the number of each: [`SHAPE_INDEX`]).
    shapes: usize,
}

static VIEWS: std::sync::Mutex<Views> = std::sync::Mutex::new(Views {
    list: Vec::new(),
    index: std::collections::BTreeMap::new(),
    by_resource: std::collections::BTreeMap::new(),
    free: Vec::new(),
    ownerless: std::collections::VecDeque::new(),
    asked_again: Vec::new(),
    shapes: 0,
});

/// Lock-free paged mirror of active `VIEWS.list[i].1` generations (`0` when freed).
/// Written only under `VIEWS`' lock; read lock-free by `view_generation_alive`
/// (`XIAOHU_FAST_VIEW_COPY`).
const VIEW_GEN_PAGE: usize = 1 << 12;
const VIEW_GEN_PAGES: usize = 1 << 12; // up to 16,777,216 entries
static VIEW_GENS: [std::sync::OnceLock<Box<[std::sync::atomic::AtomicU32]>>; VIEW_GEN_PAGES] =
    [const { std::sync::OnceLock::new() }; VIEW_GEN_PAGES];

#[inline]
fn set_view_gen(i: u32, generation: u32) {
    let idx = i as usize;
    let page_idx = idx / VIEW_GEN_PAGE;
    if let Some(slot) = VIEW_GENS.get(page_idx) {
        let page = slot.get_or_init(|| {
            (0..VIEW_GEN_PAGE)
                .map(|_| std::sync::atomic::AtomicU32::new(0))
                .collect::<Vec<_>>()
                .into_boxed_slice()
        });
        page[idx % VIEW_GEN_PAGE].store(generation, std::sync::atomic::Ordering::Release);
    }
}

#[inline]
fn view_gen_load(i: u32) -> u32 {
    let idx = i as usize;
    let Some(page) = VIEW_GENS.get(idx / VIEW_GEN_PAGE).and_then(|p| p.get()) else {
        return 0;
    };
    page[idx % VIEW_GEN_PAGE].load(std::sync::atomic::Ordering::Acquire)
}

/// Lock-free check equivalent to `view_at(i, generation).is_some()`.
#[inline]
pub(crate) fn view_generation_alive(i: u32, generation: u32) -> bool {
    match generation >> KIND_SHIFT {
        0 => generation != 0 && view_gen_load(i) == generation,
        CONSTANT => true,
        PLACED | MIP => shape_at((payload(i, generation) >> PLACED_ADDRESS_BITS) as usize).is_some(),
        _ => false,
    }
}
const VIEW_TAG: u32 = u32::from_le_bytes(*b"vVIE");

/// A record is the tag and two words, `i` and `generation` (the host keeps
/// them as one 64-bit key per slot). The top two bits of `generation` say
/// what the other 62 bits are: 0, entry `i` of the table at that
/// generation; [`CONSTANT`], a constant buffer view, whole; [`PLACED`], a
/// view of placed memory: its address and the number of its shape; [`MIP`],
/// a view of a mip handle (`crate::mips`): the handle's generation and
/// index ([`crate::mips::RECORD_BITS`], in the place of the address) and
/// the number of its shape.
const KIND_SHIFT: u32 = 30;
/// Table generations stay below the kind bits (and above 0).
const GENERATIONS: u32 = (1 << KIND_SHIFT) - 1;
const CONSTANT: u32 = 1;
const PLACED: u32 = 2;
const MIP: u32 = 3;
/// Bits of a constant buffer view's address in its record: any address a
/// program can have. The 15 bits above them are its size.
const CONSTANT_ADDRESS_BITS: u32 = 47;
/// Bits of a placed view's address in its record: placed memory is title
/// memory, which lies below 1 TiB. The 22 bits above them number its shape.
const PLACED_ADDRESS_BITS: u32 = 40;
const SHAPES: usize = 1 << (62 - PLACED_ADDRESS_BITS);

/// A view of placed memory without its address: whether it is unordered
/// access, the normalized resource description (`resource[1]` and
/// `resource[13]` padding zeroed), and the normalized 10-word D3D12 view
/// description (padding, unused union tail words, and console trailing
/// `desc[12..16]` zeroed).
type Shape = (bool, [u32; 14], [u32; 10]);

/// The shapes by number, in pages made as the numbers reach them. A shape
/// is written once, under [`VIEWS`]' lock, before any record names its
/// number, and stays: a record's shape is read with no lock ([`shape_at`]).
static SHAPE_PAGES: [std::sync::OnceLock<Box<[std::sync::OnceLock<Shape>]>>; SHAPES / SHAPE_PAGE] =
    [const { std::sync::OnceLock::new() }; SHAPES / SHAPE_PAGE];
const SHAPE_PAGE: usize = 1 << 10;

/// The shape numbered `n`.
fn shape_at(n: usize) -> Option<&'static Shape> {
    SHAPE_PAGES.get(n / SHAPE_PAGE)?.get()?.get(n % SHAPE_PAGE)?.get()
}

/// The shapes' numbers by their words' hash ([`shape_hash`]), read with no
/// lock: at the place a hash begins and the places after it, a shape's
/// number and one; 0 ends the search. A place is stored once, under
/// [`VIEWS`]' lock, after its shape is in its page. Twice as many places as
/// shapes, so a search ends. (The shapes are as many as the title has sizes
/// of buffers bound by address, hundreds of thousands in a session, and a
/// thread's own list holds few of them: what it does not hold is found
/// here, without the lock every recording thread would wait for.)
static SHAPE_INDEX: [std::sync::atomic::AtomicU32; SHAPES * 2] =
    [const { std::sync::atomic::AtomicU32::new(0) }; SHAPES * 2];

/// A shape's hash: its low bits place it in a thread's [`SHAPE_NUMBERS`],
/// its high bits in [`SHAPE_INDEX`].
fn shape_hash(shape: &Shape) -> u64 {
    let mut h = u64::from(shape.0);
    for &word in shape.1.iter().chain(&shape.2) {
        h = (h ^ u64::from(word)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        h ^= h >> 29;
    }
    h
}

/// The number of `shape`, whose hash is `h`, from [`SHAPE_INDEX`]; the
/// place for its number if it has none.
fn shape_indexed(shape: &Shape, h: u64) -> Result<u32, usize> {
    const _: () = assert!((SHAPES * 2).is_power_of_two());
    let mut at = (h >> (64 - (SHAPES * 2).trailing_zeros())) as usize;
    loop {
        match SHAPE_INDEX[at].load(std::sync::atomic::Ordering::Acquire) {
            0 => return Err(at),
            n if shape_at(n as usize - 1) == Some(shape) => return Ok(n - 1),
            _ => at = (at + 1) % (SHAPES * 2),
        }
    }
}

/// Places of a thread's [`SHAPE_NUMBERS`].
const SHAPE_NUMBERS_KEPT: usize = 1 << 9;

/// Shapes numbered, by where the number was had: the thread's own list,
/// [`SHAPE_INDEX`], under [`VIEWS`]' lock (diagnostics builds).
#[cfg(feature = "diagnostics")]
static SHAPES_NUMBERED: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// The report's line (diagnostics builds).
#[cfg(feature = "diagnostics")]
pub(crate) fn shapes_line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    let [own, indexed, locked] = [0, 1, 2].map(|i| SHAPES_NUMBERED[i].swap(0, Relaxed) as f64 / frames);
    tracing::debug!(
        "  placed views' shapes numbered per frame: {own:.0} from the thread's own list, {indexed:.0} from the index, \
         {locked:.1} under the views' lock"
    );
}

thread_local! {
    /// The numbers of the shapes the thread named last, each at the place
    /// its words hash to: a shape's number never changes, so the title's
    /// creates of placed views mostly find it here, with no lock.
    static SHAPE_NUMBERS: std::cell::RefCell<Vec<Option<(Shape, u32)>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The number of `shape` ([`Views::shape`]): from the thread's own list
/// where it is there, else from [`SHAPE_INDEX`], and under [`VIEWS`]' lock
/// only for a shape that has none yet.
fn shape_number(shape: Shape) -> Option<u32> {
    #[cfg(feature = "diagnostics")]
    let had = |by: usize| SHAPES_NUMBERED[by].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let h = shape_hash(&shape);
    let at = h as usize % SHAPE_NUMBERS_KEPT;
    let known = SHAPE_NUMBERS.with_borrow(|kept| match kept.get(at) {
        Some(Some((s, n))) if *s == shape => Some(*n),
        _ => None,
    });
    if known.is_some() {
        #[cfg(feature = "diagnostics")]
        had(0);
        return known;
    }
    let n = match shape_indexed(&shape, h) {
        Ok(n) => {
            #[cfg(feature = "diagnostics")]
            had(1);
            n
        }
        Err(_) => {
            #[cfg(feature = "diagnostics")]
            had(2);
            VIEWS.lock().unwrap_or_else(|e| e.into_inner()).shape(shape, h)?
        }
    };
    SHAPE_NUMBERS.with_borrow_mut(|kept| {
        if kept.is_empty() {
            kept.resize(SHAPE_NUMBERS_KEPT, None);
        }
        kept[at] = Some((shape, n));
    });
    Some(n)
}

/// Zero-copy-on-hit variant of [`lookup_placed_srv_fast`] (`XIAOHU_PLACED_SRV_FAST_NORM`):
/// avoids constructing a 100-byte `Shape` tuple on the stack when the TLS shape cache hits.
#[inline]
fn lookup_placed_srv_fast_parts(
    res: &[u32; 14],
    view: &[u32; 10],
    handle: u64,
) -> Option<(u32, Option<(u64, u32, u64)>, bool)> {
    let fh = fast_shape_hash_parts(false, res, view);
    let at = (fh as usize) & (PLACED_CACHE_SLOTS - 1);
    let (hit, in_sh) = PLACED_TLS.with_borrow_mut(|tls| {
        let in_sh = tls.in_shader_heap(handle);
        let entry = &tls.shapes[at];
        if entry.shape_n_plus_1 != 0
            && entry.fast_hash == fh
            && !entry.shape.0
            && entry.shape.1 == *res
            && entry.shape.2 == *view
        {
            (Some((entry.shape_n_plus_1 - 1, entry.fed_layout)), in_sh)
        } else {
            (None, in_sh)
        }
    });
    if let Some((n, fed_layout)) = hit {
        return Some((n, fed_layout, in_sh));
    }
    let shape: Shape = (false, *res, *view);
    let h = shape_hash(&shape);
    let n = match shape_indexed(&shape, h) {
        Ok(n) => n,
        Err(_) => VIEWS.lock().unwrap_or_else(|e| e.into_inner()).shape(shape, h)?,
    };
    let fed_layout = host::fed_buffer_layout(&shape.1, &shape.2);
    PLACED_TLS.with_borrow_mut(|tls| {
        tls.shapes[at] = PlacedShapeEntry {
            fast_hash: fh,
            shape,
            shape_n_plus_1: n + 1,
            fed_layout,
        };
    });
    Some((n, fed_layout, in_sh))
}

/// Fast-path normalization of a placed SRV view description (`XIAOHU_PLACED_SRV_FAST_NORM`):
/// handles `D3D12_SRV_DIMENSION_BUFFER` (`desc[1] == 1`) with direct word moves
/// (avoiding `memmove`/`memset` calls) and falls back to [`normalize_placed_view_desc`]
/// for all other dimensions.
#[inline]
fn normalize_placed_srv_view_fast(desc: &[u32; 16]) -> [u32; 10] {
    if desc[1] == 1 {
        [desc[0], 1, desc[2], 0, desc[4], desc[5], desc[6], desc[7], desc[8], 0]
    } else {
        normalize_placed_view_desc(false, desc)
    }
}

/// Combined L1-resident shape + `fed_buffer_layout` + shader-heap lookup in a
/// single TLS access for `create_placed_srv` (`XIAOHU_FAST_PLACED_VIEW`).
#[inline]
fn lookup_placed_srv_fast(shape: &Shape, handle: u64) -> Option<(u32, Option<(u64, u32, u64)>, bool)> {
    let fh = fast_shape_hash(shape);
    let at = (fh as usize) & (PLACED_CACHE_SLOTS - 1);
    let (hit, in_sh) = PLACED_TLS.with_borrow_mut(|tls| {
        let in_sh = tls.in_shader_heap(handle);
        let entry = &tls.shapes[at];
        if entry.shape_n_plus_1 != 0 && entry.fast_hash == fh && entry.shape == *shape {
            (Some((entry.shape_n_plus_1 - 1, entry.fed_layout)), in_sh)
        } else {
            (None, in_sh)
        }
    });
    if let Some((n, fed_layout)) = hit {
        return Some((n, fed_layout, in_sh));
    }
    let h = shape_hash(shape);
    let n = match shape_indexed(shape, h) {
        Ok(n) => n,
        Err(_) => VIEWS.lock().unwrap_or_else(|e| e.into_inner()).shape(*shape, h)?,
    };
    let fed_layout = host::fed_buffer_layout(&shape.1, &shape.2);
    PLACED_TLS.with_borrow_mut(|tls| {
        tls.shapes[at] = PlacedShapeEntry {
            fast_hash: fh,
            shape: *shape,
            shape_n_plus_1: n + 1,
            fed_layout,
        };
    });
    Some((n, fed_layout, in_sh))
}

/// Views named whole in their records since the start: constant buffer
/// views, views of placed memory (for the memory line of a diagnostics
/// build; the title's recording threads name tens of thousands a frame,
/// and a count all of them write is a line of memory they pass between
/// them).
#[cfg(feature = "diagnostics")]
static NAMED_WHOLE: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The two record words of the 62 bits `payload` of kind `kind`.
fn kind_words(kind: u32, payload: u64) -> [u32; 2] {
    [payload as u32, kind << KIND_SHIFT | (payload >> 32) as u32]
}

/// The 62 bits two record words carry beside their kind.
fn payload(i: u32, generation: u32) -> u64 {
    u64::from(generation & GENERATIONS) << 32 | u64::from(i)
}

/// The record words that name the constant buffer view of `size` bytes at
/// `address` whole; `None` if they cannot: an address past 47 bits, or a
/// size of 16 KiB or more that is no multiple of 256 or reaches 4 MiB (the
/// size has 15 bits: bytes below 16 KiB, else units of 256 bytes). Such a
/// view is a table entry.
fn constant_words(address: u64, size: u32) -> Option<[u32; 2]> {
    if address >> CONSTANT_ADDRESS_BITS != 0 {
        return None;
    }
    let code = if size < 1 << 14 {
        u64::from(size)
    } else if size.is_multiple_of(256) && size >> 8 < 1 << 14 {
        1 << 14 | u64::from(size >> 8)
    } else {
        return None;
    };
    Some(kind_words(CONSTANT, code << CONSTANT_ADDRESS_BITS | address))
}

/// The address and size of the constant buffer view [`constant_words`] named.
fn constant_parts(i: u32, generation: u32) -> (u64, u32) {
    let payload = payload(i, generation);
    let code = (payload >> CONSTANT_ADDRESS_BITS) as u32;
    let size = if code >> 14 == 0 { code } else { (code & 0x3fff) << 8 };
    (payload & ((1 << CONSTANT_ADDRESS_BITS) - 1), size)
}

/// The constant buffer view [`constant_words`] named.
fn constant_of(i: u32, generation: u32) -> View {
    let (address, size) = constant_parts(i, generation);
    View::Constant(address, size)
}

const _: () = {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_SHADER_RESOURCE_VIEW_DESC, D3D12_UNORDERED_ACCESS_VIEW_DESC,
    };
    assert!(std::mem::size_of::<D3D12_SHADER_RESOURCE_VIEW_DESC>() == 40);
    assert!(std::mem::offset_of!(D3D12_SHADER_RESOURCE_VIEW_DESC, Shader4ComponentMapping) == 8);
    assert!(std::mem::offset_of!(D3D12_SHADER_RESOURCE_VIEW_DESC, Anonymous) == 16);
    assert!(std::mem::size_of::<D3D12_UNORDERED_ACCESS_VIEW_DESC>() == 40);
    assert!(std::mem::offset_of!(D3D12_UNORDERED_ACCESS_VIEW_DESC, ViewDimension) == 4);
    assert!(std::mem::offset_of!(D3D12_UNORDERED_ACCESS_VIEW_DESC, Anonymous) == 8);
};

/// Normalizes the 10-word D3D12 SRV/UAV description of a placed view by
/// zeroing unread struct alignment padding (SRV `desc[3]`) and unused union
/// tail words for each `ViewDimension` (`desc[1]`), preserving every live
/// field.
fn normalize_placed_view_desc(unordered: bool, desc: &[u32; 16]) -> [u32; 10] {
    let mut w = [0u32; 10];
    w.copy_from_slice(&desc[..10]);
    if !unordered {
        // D3D12_SHADER_RESOURCE_VIEW_DESC:
        //   w[0]: Format, w[1]: ViewDimension, w[2]: Shader4ComponentMapping,
        //   w[3]: 4-byte alignment gap before 8-byte-aligned Anonymous union,
        //   w[4..10]: union payload.
        w[3] = 0;
        let tail_from = match w[1] {
            1 => 9,  // BUFFER: FirstElement(4,5), NumElements(6), StructureByteStride(7), Flags(8); pad(9)
            2 => 7,  // TEXTURE1D: MostDetailedMip(4), MipLevels(5), ResourceMinLODClamp(6)
            3 => 9,  // TEXTURE1DARRAY: MostDetailedMip(4), MipLevels(5), FirstArraySlice(6), ArraySize(7), ResourceMinLODClamp(8)
            4 => 8,  // TEXTURE2D: MostDetailedMip(4), MipLevels(5), PlaneSlice(6), ResourceMinLODClamp(7)
            5 => 10, // TEXTURE2DARRAY: MostDetailedMip(4), MipLevels(5), FirstArraySlice(6), ArraySize(7), PlaneSlice(8), ResourceMinLODClamp(9)
            6 => 4,  // TEXTURE2DMS: UnusedField_NothingToDefine(4)
            7 => 6,  // TEXTURE2DMSARRAY: FirstArraySlice(4), ArraySize(5)
            8 => 7,  // TEXTURE3D: MostDetailedMip(4), MipLevels(5), ResourceMinLODClamp(6)
            9 => 7,  // TEXTURECUBE: MostDetailedMip(4), MipLevels(5), ResourceMinLODClamp(6)
            10 => 9, // TEXTURECUBEARRAY: MostDetailedMip(4), MipLevels(5), First2DArrayFace(6), NumCubes(7), ResourceMinLODClamp(8)
            11 => 6, // RAYTRACING_ACCELERATION_STRUCTURE: Location(4,5)
            _ => 10, // Unknown dimension: preserve union words
        };
        w[tail_from..].fill(0);
    } else {
        // D3D12_UNORDERED_ACCESS_VIEW_DESC:
        //   w[0]: Format, w[1]: ViewDimension,
        //   w[2..10]: Anonymous union (starts at offset 8, no gap).
        let tail_from = match w[1] {
            1 => 9,  // BUFFER: FirstElement(2,3), NumElements(4), StructureByteStride(5), CounterOffsetInBytes(6,7), Flags(8); pad(9)
            2 => 3,  // TEXTURE1D: MipSlice(2)
            3 => 5,  // TEXTURE1DARRAY: MipSlice(2), FirstArraySlice(3), ArraySize(4)
            4 => 4,  // TEXTURE2D: MipSlice(2), PlaneSlice(3)
            5 => 6,  // TEXTURE2DARRAY: MipSlice(2), FirstArraySlice(3), ArraySize(4), PlaneSlice(5)
            6 => 2,  // TEXTURE2DMS: UnusedField_NothingToDefine(2)
            7 => 4,  // TEXTURE2DMSARRAY: FirstArraySlice(2), ArraySize(3)
            8 => 5,  // TEXTURE3D: MipSlice(2), FirstWSlice(3), WSize(4)
            _ => 10, // Unknown dimension: preserve union words
        };
        w[tail_from..].fill(0);
    }
    w
}

/// Zeroes struct padding, unused union tail words, and unread console
/// trailing words (`12..16`) in a 16-word placed view description while
/// preserving its address (`10..12`).
fn normalize_placed_desc(unordered: bool, desc: &[u32; 16]) -> [u32; 16] {
    let mut out = [0u32; 16];
    out[..10].copy_from_slice(&normalize_placed_view_desc(unordered, desc));
    out[10] = desc[10];
    out[11] = desc[11];
    out
}

/// A placed view's normalized shape and its address.
fn shape_of(unordered: bool, resource: &[u32; 14], desc: &[u32; 16]) -> (Shape, u64) {
    let key = crate::resource::placed_desc_key(resource);
    let words = normalize_placed_view_desc(unordered, desc);
    (
        (unordered, key, words),
        u64::from(desc[10]) | u64::from(desc[11]) << 32,
    )
}

/// The record words that name the view of placed memory at `address` with
/// shape number `shape`.
fn placed_words(shape: u32, address: u64) -> [u32; 2] {
    kind_words(PLACED, u64::from(shape) << PLACED_ADDRESS_BITS | address)
}

/// The view of placed memory [`placed_words`] named, or of a mip handle
/// [`mip_words`] named.
fn placed_of(i: u32, generation: u32) -> Option<View> {
    let payload = payload(i, generation);
    let bits = payload & ((1 << PLACED_ADDRESS_BITS) - 1);
    let address = if generation >> KIND_SHIFT == MIP { crate::mips::from_record(bits) } else { bits };
    let &(unordered, resource, words) = shape_at((payload >> PLACED_ADDRESS_BITS) as usize)?;
    let mut desc = [0u32; 16];
    desc[..10].copy_from_slice(&words);
    (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
    Some(View::Placed(unordered, resource, desc))
}

/// The record words that name the view of the mip handle `handle` with
/// shape number `shape`: the handle's [`crate::mips::RECORD_BITS`] bits
/// where a placed view has its address.
fn mip_words(shape: u32, handle: u64) -> [u32; 2] {
    const _: () = assert!(crate::mips::RECORD_BITS == PLACED_ADDRESS_BITS);
    kind_words(MIP, u64::from(shape) << PLACED_ADDRESS_BITS | crate::mips::to_record(handle))
}

/// How many table entries of views without a resource are kept
/// ([`Views::ownerless`]). Once the shapes of placed views are full (the
/// title makes far more of them than it has kinds of textures when their
/// padding is left as the stack held it: 4,194,304 after half an hour),
/// every placed view it writes becomes such an entry, some 15,000 a second.
/// Kept for the run they took 16.7 GB after 70 minutes and the frame time
/// doubled, which is the slowdown and the stuttering sound after long play.
/// A descriptor names the view it was written with for a frame or a few, so
/// the oldest of a million are long out of use. `XIAOHU_OWNERLESS_VIEWS=<n>`
/// (or `VICTORY_OWNERLESS_VIEWS=<n>`) keeps `n` (0: all, as before).
fn ownerless_cap() -> usize {
    static CAP: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| {
        ["XIAOHU_OWNERLESS_VIEWS", "VICTORY_OWNERLESS_VIEWS"]
            .iter()
            .find_map(|name| std::env::var(name).ok())
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(1 << 20)
    })
}

/// How full the views' table is, for [`fill_line`]: placed views' shapes
/// numbered, table entries of views without a resource kept, and placed
/// views since the last line that found the shapes full (each took
/// [`VIEWS`]' lock to become such an entry). Written under that lock, on
/// the paths that number a new shape or make a new entry only.
static FILL: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];
/// Whether the shapes have been full, and the entries without a resource at
/// their cap, yet: each is told once.
static FILL_TOLD: [std::sync::atomic::AtomicBool; 2] = [const { std::sync::atomic::AtomicBool::new(false) }; 2];

/// Tells once that `FILL_TOLD[which]` has happened.
fn tell_once(which: usize, text: impl FnOnce() -> String) {
    use std::sync::atomic::Ordering::Relaxed;
    if !FILL_TOLD[which].load(Relaxed) && !FILL_TOLD[which].swap(true, Relaxed) {
        tracing::warn!("{}", text());
    }
}

/// Whether a line kept to one every `every` ms is due at `now`: the first
/// caller at or past `next` moves it on.
fn due(next: &std::sync::atomic::AtomicU64, now: u64, every: u64) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let at = next.load(Relaxed);
    now >= at && next.compare_exchange(at, now + every, Relaxed, Relaxed).is_ok()
}

/// The text of [`fill_line`].
fn fill_text(shapes: u64, ownerless: u64, cap: usize, full: u64) -> String {
    let cap = if cap == 0 { "no cap".to_owned() } else { format!("cap {cap}") };
    format!(
        "views' table: placed views' shapes {shapes} of {SHAPES} ({:.1}%); entries without a resource {ownerless} \
         ({cap}); placed views that found the shapes full since the last line: {full}",
        shapes as f64 * 100.0 / SHAPES as f64,
    )
}

/// One line every five minutes (all builds) on how full the views' table
/// is: a long session slows as the shapes of placed views fill and new
/// placed views then become entries under [`VIEWS`]' lock. With it, one on
/// what the slot-upkeep worker did, once it runs ([`upkeep`]).
pub(crate) fn fill_line() {
    use std::sync::atomic::Ordering::Relaxed;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if !due(&NEXT, crate::host::now_ms(), 300_000) {
        return;
    }
    let text = fill_text(FILL[0].load(Relaxed), FILL[1].load(Relaxed), ownerless_cap(), FILL[2].swap(0, Relaxed));
    tracing::info!("{text}");
    if let Some(text) = upkeep::line() {
        tracing::info!("{text}");
    }
}

impl Views {
    /// The number of `shape`, a new one if it is not there yet; `None` when
    /// the shapes are full (the view is then a table entry).
    fn shape(&mut self, shape: Shape, h: u64) -> Option<u32> {
        // (Another thread may have numbered it since the caller looked.)
        let place = match shape_indexed(&shape, h) {
            Ok(n) => return Some(n),
            Err(place) => place,
        };
        if self.shapes >= SHAPES {
            FILL[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            tell_once(0, || format!("views' table: placed views' shapes are full ({SHAPES}); new ones become entries"));
            return None;
        }
        let at = self.shapes;
        let page = SHAPE_PAGES[at / SHAPE_PAGE].get_or_init(|| (0..SHAPE_PAGE).map(|_| std::sync::OnceLock::new()).collect());
        let _ = page[at % SHAPE_PAGE].set(shape);
        self.shapes += 1;
        FILL[0].store(self.shapes as u64, std::sync::atomic::Ordering::Relaxed);
        SHAPE_INDEX[place].store(at as u32 + 1, std::sync::atomic::Ordering::Release);
        Some(at as u32)
    }

    /// The record words of `view` as a table entry: its entry (a new or a
    /// freed one if the view is not there yet) and that entry's generation.
    fn entry(&mut self, view: View) -> [u32; 2] {
        self.entry_kept(view, ownerless_cap())
    }

    /// [`entry`](Self::entry), keeping at most `cap` entries of views
    /// without a resource (0: all).
    ///
    /// Past the cap the oldest entry goes, unless the title asked for its
    /// view again since it was queued: that one is queued again (a second
    /// chance) and the next oldest is looked at. Evicting by creation alone
    /// dropped a view the title was still using, as on a drive back into
    /// an area seen before, whose slots then read as no view (#3237). The
    /// cap, and so the memory, stay as they were; each entry is passed over
    /// at most once for each time it is asked for again.
    fn entry_kept(&mut self, view: View, cap: usize) -> [u32; 2] {
        let ownerless = view.resources() == [0, 0] && matches!(view, View::Constant(..) | View::Placed(..));
        let fresh = !self.index.contains_key(&view);
        let words = self.entry_made(view);
        if !ownerless {
            return words;
        }
        let i = words[0] as usize;
        let bit = 1u64 << (i % 64);
        if !fresh {
            if cap != 0 {
                if self.asked_again.len() <= i / 64 {
                    self.asked_again.resize(i / 64 + 1, 0);
                }
                self.asked_again[i / 64] |= bit;
            }
            return words;
        }
        if let Some(word) = self.asked_again.get_mut(i / 64) {
            *word &= !bit;
        }
        // Room is made before the new entry is queued, so it is never the
        // one passed over to.
        while cap != 0 && self.ownerless.len() >= cap {
            tell_once(1, || format!("views' table: entries without a resource reached their cap ({cap})"));
            let (i, generation) = self.ownerless.pop_front().expect("as long as cap");
            let (word, bit) = (i as usize / 64, 1u64 << (i % 64));
            let current = self.list.get(i as usize).is_some_and(|&(_, g)| g == generation);
            if current && self.asked_again.get(word).is_some_and(|bits| bits & bit != 0) {
                self.asked_again[word] &= !bit;
                self.ownerless.push_back((i, generation));
            } else {
                self.free_ownerless(i, generation);
            }
        }
        self.ownerless.push_back((words[0], words[1]));
        FILL[1].store(self.ownerless.len() as u64, std::sync::atomic::Ordering::Relaxed);
        words
    }

    /// Frees entry `i` if it still holds the view it had at `generation`
    /// (it may have been freed and made again for another view since).
    /// A slot still naming that generation reads as no view. The host
    /// descriptor stays until the title writes the slot again: these are
    /// the oldest of a million, and a placed view is rewritten within a
    /// frame, so telling the heap pass to remake them would null a slot
    /// the title has not replaced yet.
    fn free_ownerless(&mut self, i: u32, generation: u32) {
        let Some((view, current)) = self.list.get(i as usize).cloned() else {
            return;
        };
        if current != generation || self.index.get(&view) != Some(&i) {
            return;
        }
        self.index.remove(&view);
        self.list[i as usize].1 = ((generation + 1) & GENERATIONS).max(1);
        set_view_gen(i, 0);
        self.free.push(i);
    }

    fn entry_made(&mut self, view: View) -> [u32; 2] {
        let i = match self.index.get(&view) {
            Some(&i) => i,
            None => {
                let i = match self.free.pop() {
                    Some(i) => {
                        self.list[i as usize].0 = view.clone();
                        i
                    }
                    None => {
                        self.list.push((view.clone(), 1));
                        self.list.len() as u32 - 1
                    }
                };
                for r in view.resources().into_iter().filter(|&r| r != 0) {
                    self.by_resource.entry(r).or_default().push(i);
                }
                self.index.insert(view, i);
                set_view_gen(i, self.list[i as usize].1);
                i
            }
        };
        [i, self.list[i as usize].1]
    }
}

/// The two words that name `view` in a record: the view itself where its
/// kind allows ([`Views`]), else its table entry.
fn words_for(view: View) -> [u32; 2] {
    match &view {
        View::Constant(address, size) => {
            if let Some(words) = constant_words(*address, *size) {
                #[cfg(feature = "diagnostics")]
                NAMED_WHOLE[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return words;
            }
        }
        View::Placed(unordered, resource, desc) => {
            let (shape, address) = shape_of(*unordered, resource, desc);
            if crate::mips::is_handle(address)
                && let Some(shape) = shape_number(shape)
            {
                return mip_words(shape, address);
            }
            if address >> PLACED_ADDRESS_BITS == 0
                && let Some(shape) = shape_number(shape)
            {
                #[cfg(feature = "diagnostics")]
                NAMED_WHOLE[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return placed_words(shape, address);
            }
            let mut normalized = [0u32; 16];
            normalized[..10].copy_from_slice(&shape.2);
            (normalized[10], normalized[11]) = (address as u32, (address >> 32) as u32);
            return VIEWS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(View::Placed(shape.0, shape.1, normalized));
        }
        _ => {}
    }
    VIEWS.lock().unwrap_or_else(|e| e.into_inner()).entry(view)
}

/// For the memory line: the distinct views kept ([`Views`]), those of them
/// free for reuse, and the bytes the table and its index hold for them (an
/// estimate: an entry of the table, and one of the index with its share of
/// a tree node; the shapes, and the pages of their index); then the entries that are constant
/// buffer views and views of placed memory (those that did not fit a
/// record), the shapes of
/// placed views kept, and the views named whole in their records since the
/// start: constant buffer views, views of placed memory.
#[cfg(feature = "diagnostics")]
pub(crate) fn views_kept() -> [u64; 8] {
    use std::sync::atomic::Ordering::Relaxed;
    let views = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
    let each = size_of::<(View, u32)>() as u64;
    let shape = size_of::<Shape>() as u64;
    let (mut constants, mut placed) = (0, 0);
    for (view, _) in &views.list {
        match view {
            View::Constant(..) => constants += 1,
            View::Placed(..) => placed += 1,
            _ => {}
        }
    }
    [
        views.list.len() as u64,
        views.free.len() as u64,
        views.list.capacity() as u64 * each
            + views.index.len() as u64 * each * 3 / 2
            + views.asked_again.capacity() as u64 * 8
            + views.shapes.next_multiple_of(SHAPE_PAGE) as u64 * shape
            // (The index: a page for each shape until all its pages are touched.)
            + (views.shapes as u64 * 4096).min(SHAPES as u64 * 8),
        constants,
        placed,
        views.shapes as u64,
        NAMED_WHOLE[0].load(Relaxed),
        NAMED_WHOLE[1].load(Relaxed),
    ]
}

impl View {
    /// The resource objects the view names.
    fn resources(&self) -> [usize; 2] {
        match *self {
            View::Shader(r, _) => [r, 0],
            View::Unordered(r, counter, _) => [r, counter],
            _ => [0, 0],
        }
    }

    /// The texture object the view is of, if that texture has no host copy
    /// yet (`crate::resource::host_waits`): a slot written with such a
    /// view is left null until the texture is first used.
    fn waiting_texture(&self) -> Option<usize> {
        match *self {
            View::Shader(r, _) | View::Unordered(r, _, _)
                if crate::resource::host_waits(r as This) =>
            {
                Some(r)
            }
            _ => None,
        }
    }
}

/// Title slots (their handles) written with a view of a texture object
/// that had no host copy then, by texture. A title texture gets its host
/// copy on first use (`resource.rs` `Hosted`), and the title
/// writes each texture's views into its view heap when it creates the
/// texture: making those host slots would make every host copy at once.
/// They are made when the texture is: translated shaders index the heap
/// directly, so a slot is not always made again by the draw that reads it.
/// A texture the title fills gets its copy for them when it has both a
/// statement of the title's and a slot here, whichever comes second: at the
/// view's write if the statement stands (`host::HostHeap::mirror_by`), at
/// the statement if slots wait (`crate::texevents` `feed`). With no
/// statement its slots stay null, which read the zeros its copy would hold.
static WAITING: std::sync::Mutex<std::collections::BTreeMap<usize, Vec<u64>>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Textures given their host copy since [`make_waiting`] last ran.
static MADE_LATE: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

/// Textures the title fills and has stated written whose view a slot made
/// inside a submission's drain was found to hold, with no host copy
/// ([`stated_late`]): the next submission makes their copies.
static STATED_LATE: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

/// A slot made inside a submission's drain holds a view of `resource`, a
/// texture the title fills and has stated written, which has no host copy.
/// Made there, the copy's fill (`crate::texevents` `object_made`) would be
/// sent with the next submission, behind the lists this one sends: the slot
/// waits ([`wait_for`]) and the next submission makes the copy, then the
/// slot, then sends the fill ([`make_waiting`], `Host::object_send`).
/// So does a slot whose write found no statement and whose texture was
/// stated written before the slot was waiting: that statement found no slot
/// (`host::HostHeap::mirror_by`).
pub(crate) fn stated_late(resource: usize) {
    STATED_LATE.lock().unwrap_or_else(|e| e.into_inner()).push(resource);
}

/// Whether slots wait for the host copy of texture `resource` ([`WAITING`]).
pub(crate) fn waits(resource: usize) -> bool {
    WAITING.lock().unwrap_or_else(|e| e.into_inner()).get(&resource).is_some_and(|slots| !slots.is_empty())
}

/// Diagnostics, since the start: what the title's statements made.
/// Slots made at
/// the write of a shader view the title placed at an object's memory, and
/// those of them the host made no view for; host copies of textures the
/// title fills made at a view's write because the title had stated them
/// written, and such views found by a slot made inside a drain (left to
/// the next submission); host copies made at a statement because slots
/// waited for them.
#[cfg(feature = "diagnostics")]
pub(crate) static MAKINGS: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];
#[cfg(feature = "diagnostics")]
pub(crate) const PLACED_AT_WRITE: usize = 0;
#[cfg(feature = "diagnostics")]
pub(crate) const PLACED_AT_WRITE_NULL: usize = 1;
#[cfg(feature = "diagnostics")]
pub(crate) const COPY_AT_WRITE: usize = 2;
#[cfg(feature = "diagnostics")]
pub(crate) const COPY_LEFT_BY_DRAIN: usize = 3;
#[cfg(feature = "diagnostics")]
pub(crate) const COPY_AT_STATEMENT: usize = 4;

/// The report's line of [`MAKINGS`] (diagnostics builds).
#[cfg(feature = "diagnostics")]
pub(crate) fn makings_line() {
    let [placed, null, write, drain, statement] = MAKINGS.each_ref().map(|c| c.load(std::sync::atomic::Ordering::Relaxed));
    tracing::debug!(
        "texture views made at the title's statements since the start: {placed} slots made at the write of a view \
         placed at an object's memory ({null} of them null: the host made no view); host copies of textures the \
         title fills made because the title had stated them written: {write} at a view's write ({drain} more found \
         by a slot made inside a drain and left to the next submission), {statement} at the statement for slots \
         that waited"
    );
}

/// Title texture `resource` was given its host copy (called under that
/// texture's own lock: nothing else is locked here).
pub(crate) fn texture_made(resource: usize) {
    MADE_LATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(resource);
}

/// The slot at `handle` was written with a view of texture `resource`,
/// which has no host copy: it waits for one.
fn wait_for(resource: usize, handle: u64) {
    /// A texture with more slots waiting than this is in use for all we
    /// know (its views are being copied about): its host copy is made.
    const MOST: usize = 64;
    let many = {
        let mut waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
        let slots = waiting.entry(resource).or_default();
        if !slots.contains(&handle) {
            slots.push(handle);
        }
        slots.len() > MOST
    };
    if many {
        // Makes it, and notes it made.
        let _desc_init = crate::poolheap::descriptor_init_scope();
        let _ = crate::resource::host_copy(resource as This);
    } else if !crate::resource::host_waits(resource as This) {
        // Made by another thread since the slot was looked at: that making
        // may have been taken by `make_waiting` before this slot was noted.
        texture_made(resource);
    } else if crate::perf_flags::tex_obj_ahead().includes_viewed() {
        crate::alloc_bg::enqueue_tex_obj_viewed(resource);
    }
}

/// Makes the host slots that waited for a texture's host copy, for the
/// textures made since the last call. Called before a submission runs, by
/// the thread that submits: a slot is read when a list runs.
pub(crate) fn make_waiting() {
    // The copies a drain left to this submission ([`stated_late`]), first:
    // each making notes its texture made, for the slots below.
    let stated = std::mem::take(&mut *STATED_LATE.lock().unwrap_or_else(|e| e.into_inner()));
    for resource in stated {
        let _desc_init = crate::poolheap::descriptor_init_scope();
        crate::resource::host_copy_stated(resource as This);
    }
    let made = std::mem::take(&mut *MADE_LATE.lock().unwrap_or_else(|e| e.into_inner()));
    for resource in made {
        let handles = WAITING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&resource);
        for handle in handles.into_iter().flatten() {
            // Only if the slot still holds a view of that texture: the
            // title may have written it since (and a view of another
            // texture without a host copy must go on waiting).
            // (Looked up first: the handle is read only while its heap is
            // there, and that stays until this slot is done.)
            let _reading = SlotReading::begin();
            let Some((heap, index)) = shader_slot(handle) else {
                continue;
            };
            let same = match view(handle) {
                Some(View::Shader(r, _) | View::Unordered(r, _, _)) => r == resource,
                _ => false,
            };
            if same && let Some(host) = heap.host.get() {
                host.mirror(index, handle, true);
            }
        }
    }
}

fn record(handle: u64, view: View) {
    if write_record(handle, view) {
        mirror(handle, host::By::Write);
    }
}

/// Writes `view`'s record at `handle` without making the host slot. False
/// for no slot.
fn write_record(handle: u64, view: View) -> bool {
    if handle == 0 {
        return false;
    }
    // A sampler's slot is 16 bytes; a view's 32, whose words past the
    // record carry nothing.
    let carried = (!matches!(view, View::Sampler(_) | View::ConsoleSampler(_))).then_some([0; 5]);
    let [i, generation] = words_for(view);
    write_words(handle, i, generation, carried);
    true
}

/// Writes the record words of view entry `i` of `generation` at `handle`
/// (not 0); in a view's slot (32 bytes) with the five words `carried`
/// after them ([`Record::carried`]).
///
/// With `XIAOHU_RECORDER_FAST` a view made right in one of the title's
/// persistent tables counts as a write of the table, as a copy into it does
/// ([`copy_simple`]). The title is not known to make one so; more binds rest on
/// that count alone with the switch. So does `XIAOHU_THIN_CHECK`, which finds a
/// table written before its draws are translated by that count.
fn write_words(handle: u64, i: u32, generation: u32, carried: Option<[u32; 5]>) {
    store_words(handle, i, generation, carried);
    if carried.is_some() && (crate::perf_flags::recorder_fast() || crate::list::thin_check::on()) {
        crate::tablefill::written(handle, 32);
    }
}

/// [`write_words`]' write itself.
fn store_words(handle: u64, i: u32, generation: u32, carried: Option<[u32; 5]>) {
    let _writing = writing(handle);
    match carried {
        Some([a, b, c, d, e]) => {
            #[cfg(target_arch = "x86_64")]
            if crate::perf_flags::desc_stripe_page() && handle.is_multiple_of(16) {
                // SAFETY: `handle` is 16-byte aligned and points to a 32-byte view descriptor slot.
                unsafe {
                    let lo: core::arch::x86_64::__m128i = std::mem::transmute([VIEW_TAG, i, generation, a]);
                    let hi: core::arch::x86_64::__m128i = std::mem::transmute([b, c, d, e]);
                    core::arch::x86_64::_mm_store_si128(handle as *mut core::arch::x86_64::__m128i, lo);
                    core::arch::x86_64::_mm_store_si128((handle + 16) as *mut core::arch::x86_64::__m128i, hi);
                }
                return;
            }
            // SAFETY: the handle is a view's descriptor slot, 32 bytes.
            unsafe { (handle as *mut [u32; 8]).write_unaligned([VIEW_TAG, i, generation, a, b, c, d, e]) };
        }
        // SAFETY: the handle is a descriptor slot, at least 16 bytes.
        None => unsafe { (handle as *mut [u32; 3]).write_unaligned([VIEW_TAG, i, generation]) },
    }
}

/// A slot's record is read by threads other than the one that writes it:
/// the title writes records on its threads (view creation, descriptor
/// copies) while recording threads make host slots from them at binds and
/// the submitting thread at its drain ([`read_record`]). A record is
/// several words, and a read that met a write half done would take the
/// index of one record with the generation of another: a lookup that
/// misses, or names another view.
///
/// So every write of a record the layer makes is counted in a stripe of
/// record addresses ([`writing`]): the low bits of the stripe's word count
/// the writes under way, the bits above ([`STRIPE_DONE`]) the writes done.
/// A reader reads the stripe's word, the record, and the word again, and
/// keeps what it read only if no write was under way and none finished
/// meanwhile; else it reads again. The reader pays two loads and takes no
/// lock; writers in a stripe count with no lock either, and the stripes
/// are a line of memory each, so writers of slots apart do not share one
/// (slots in a row lie in stripes in a row).
///
/// The title's own stores into records are not counted: the pool's push
/// of a freed slot (`crate::slotfree`) stores one word, the free list's
/// link, over the tag, and the transient tables' fill
/// (`descriptor_table_fill`) copies each record as one 32-byte store. A
/// reader reads a record's first 16 bytes, which hold the tag, index and
/// generation, as one aligned 16-byte load ([`read_words`]), which the
/// processors with AVX the title needs carry out whole; against those
/// stores it reads the record before or after, never a mix.
#[repr(align(128))]
struct Stripe(std::sync::atomic::AtomicU64);
const STRIPES_LEGACY: usize = 64;
const STRIPES_BLOCK: usize = 256;
static STRIPE: [Stripe; STRIPES_BLOCK] = [const { Stripe(std::sync::atomic::AtomicU64::new(0)) }; STRIPES_BLOCK];
/// A stripe's word: the writes under way below this, the writes done in
/// units of it.
const STRIPE_DONE: u64 = 1 << 16;

/// The stripe of the record at `handle`: block-hashed (`(handle >> 10) & 255`,
/// 32 slots / 1 KiB per stripe) under `XIAOHU_DESC_STRIPE_PAGE` so sequential
/// writes on each thread stay on one L1-hot stripe cache line instead of
/// sweeping all 64 stripes across cores, or by 32-byte slot when disabled.
#[inline]
fn stripe(handle: u64) -> &'static std::sync::atomic::AtomicU64 {
    if crate::perf_flags::desc_stripe_page() {
        &STRIPE[(handle >> 10) as usize & (STRIPES_BLOCK - 1)].0
    } else {
        &STRIPE[(handle >> 5) as usize & (STRIPES_LEGACY - 1)].0
    }
}

/// A write of the record at a handle under way ([`writing`]).
pub(crate) struct Writing(&'static std::sync::atomic::AtomicU64);

impl Drop for Writing {
    fn drop(&mut self) {
        // The record's words are stored before the write counts done; and
        // that is so to everyone before the writer asks the slot's key
        // (`host::HostHeap::take_over`; the same instruction on x86).
        self.0.fetch_add(STRIPE_DONE - 1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The layer is about to write the record at `handle` (its stores follow,
/// and end when the guard goes): readers of the stripe read again until it
/// is done ([`Stripe`]). Holds no lock; nothing is to be waited for while
/// a guard is held.
pub(crate) fn writing(handle: u64) -> Writing {
    use std::sync::atomic::{Ordering, fence};
    let stripe = stripe(handle);
    stripe.fetch_add(1, Ordering::Relaxed);
    // The count is seen before any of the record's words.
    fence(Ordering::Release);
    Writing(stripe)
}

/// Spin iterations in [`read_record`] before sleeping 1 ms.
///
/// 32 spins (~1 µs) caused command-list recording threads to hit 1 ms sleeps
/// on ordinary, unpreempted writes to other slots in the same stripe, producing
/// periodic 50–100 ms frame-time spikes on Windows (first measured in #923).
/// 2048 spins (~tens of µs) lets normal writers finish without sleeping while
/// still backing off to 1 ms when a writer is genuinely preempted.
const READ_SPINS: u32 = 2048;

/// Checkpoints inside the second half of [`READ_SPINS`] where a contended
/// reader yields briefly (`XIAOHU_DESC_READ_YIELD=1`) before falling back to
/// a 1 ms sleep: four evenly spaced chances for a preempted writer to finish
/// its stripe write without extending the spin budget.
#[inline]
fn should_yield_read_retry(spins_left: u32) -> bool {
    matches!(spins_left, 1024 | 768 | 512 | 256) && crate::perf_flags::desc_read_yield()
}

/// The first `N` words of the record at `handle` (3: tag, index,
/// generation; 8: a view's whole record), never parts of two writes
/// ([`Stripe`]).
pub(crate) fn read_record<const N: usize>(handle: u64) -> [u32; N] {
    #[cfg(test)]
    use read_tests::{read_words, sleep, spin_loop, yield_now};
    #[cfg(not(test))]
    use std::{hint::spin_loop, thread::{sleep, yield_now}};
    use std::sync::atomic::{Ordering, fence};
    let stripe = stripe(handle);
    let mut spins_left = READ_SPINS;
    let mut retried = false;
    let mut yielded = false;
    let mut slept = false;
    loop {
        let before = stripe.load(Ordering::Acquire);
        if before.is_multiple_of(STRIPE_DONE) {
            let words = read_words::<N>(handle);
            // The words are read before the stripe is read again.
            fence(Ordering::Acquire);
            if stripe.load(Ordering::Relaxed) == before {
                if retried {
                    #[cfg(feature = "diagnostics")]
                    RECORDS[READS_RETRIED].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if crate::perf_flags::desc_read_yield() {
                        crate::perf_flags::note_desc_read_retry_done(yielded, slept);
                    }
                }
                return words;
            }
        }
        retried = true;
        // A preempted lower-priority writer needs a runnable CPU to finish.
        // Yielding only to other runnable peers can keep all cores busy.
        if spins_left > 0 {
            spins_left -= 1;
            if should_yield_read_retry(spins_left) {
                yielded = true;
                crate::perf_flags::note_desc_read_yield();
                yield_now();
            } else {
                spin_loop();
            }
        } else {
            slept = true;
            if crate::perf_flags::desc_read_yield() {
                crate::perf_flags::note_desc_read_sleep();
            }
            sleep(std::time::Duration::from_millis(1));
        }
    }
}

/// The first `N` words at `handle`: at a 16-byte boundary (a slot of the
/// title's heaps) by 16-byte loads, each one access.
fn read_words<const N: usize>(handle: u64) -> [u32; N] {
    #[cfg(target_arch = "x86_64")]
    if handle.is_multiple_of(16) {
        let mut words = [0; N];
        for (k, part) in words.chunks_mut(4).enumerate() {
            // SAFETY: inside the slot (16 bytes at least, 32 for a view's
            // whole record), aligned; volatile, so one load of the 16 bytes.
            let four: [u32; 4] = unsafe {
                std::mem::transmute(((handle + 16 * k as u64) as *const core::arch::x86_64::__m128i).read_volatile())
            };
            part.copy_from_slice(&four[..part.len()]);
        }
        return words;
    }
    // SAFETY: the handle is a descriptor slot the title passes back.
    unsafe { (handle as *const [u32; N]).read_unaligned() }
}

/// Diagnostics, per frame: record reads that read again for a write of the
/// layer's under way in their stripe ([`read_record`]); records of texture
/// events written ([`event_record`]), and of them those that waited for a
/// making of their slot; ends of a linger refused at the null because the
/// slot was held, shown or made again since (`host::HostHeap::unmake_shown`);
/// slots made again whatever their record ([`remake`]), and of them those
/// kept on what they showed (`host::HostHeap::remake`).
#[cfg(feature = "diagnostics")]
pub(crate) static RECORDS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];
#[cfg(feature = "diagnostics")]
pub(crate) const READS_RETRIED: usize = 0;
#[cfg(feature = "diagnostics")]
pub(crate) const EVENT_WRITES: usize = 1;
#[cfg(feature = "diagnostics")]
pub(crate) const EVENT_WRITES_WAITED: usize = 2;
#[cfg(feature = "diagnostics")]
pub(crate) const LINGER_REFUSED: usize = 3;
#[cfg(feature = "diagnostics")]
pub(crate) const REMADE: usize = 4;
#[cfg(feature = "diagnostics")]
pub(crate) const REMADE_KEPT: usize = 5;

/// The report's line of [`RECORDS`] (diagnostics builds).
#[cfg(feature = "diagnostics")]
pub(crate) fn records_line(frames: f64) {
    let [retried, events, waited, refused, remade, kept] =
        RECORDS.each_ref().map(|c| c.swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames);
    tracing::debug!(
        "  view records per frame: {retried:.2} reads read again for a write under way; {events:.1} written by \
         texture events, {waited:.2} of them after a making of their slot; {refused:.2} ends of a linger refused at \
         the null (the slot held, shown or made again since); {remade:.1} slots made again whatever their record, \
         {kept:.2} of them kept on what they showed"
    );
}

/// Table entries whose view a release ended ([`forget`]): the last
/// [`ENDED_LOG`] of them as (count after it, entry), and in [`ENDED_COUNT`]
/// how many there were. For what keeps, from one frame to the next, what a
/// slot's view reads without a draw naming the slot (`crate::draw`'s pass
/// over the buffer views shaders pick by index): it hears of a release
/// here. A table's entry hears of it at once (`stage::forgot`).
static ENDED: std::sync::Mutex<std::collections::VecDeque<(u64, u32)>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());
static ENDED_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Entries [`ENDED`] keeps: after more releases than this between two asks,
/// the asker is told that it does not have them all.
const ENDED_LOG: usize = 1 << 18;

/// How many table entries releases have ended so far. A record read after
/// this count names a view a later release ends only with a later count.
pub(crate) fn ended_count() -> u64 {
    ENDED_COUNT.load(std::sync::atomic::Ordering::SeqCst)
}

/// The table entries whose views releases ended with counts in
/// `(after, upto]`; `None` if the log no longer has them all.
pub(crate) fn ended_in(after: u64, upto: u64) -> Option<Vec<u32>> {
    if upto <= after {
        return Some(Vec::new());
    }
    let log = ENDED.lock().unwrap_or_else(|e| e.into_inner());
    if log.front().is_none_or(|e| e.0 > after + 1) {
        return None;
    }
    Some(log.iter().rev().skip_while(|e| e.0 > upto).take_while(|e| e.0 > after).map(|e| e.1).collect())
}

/// The table entry named by the same record snapshot as the view. A view
/// the record holds whole is of no resource object.
fn entry_of([tag, i, generation]: [u32; 3]) -> Option<u32> {
    (tag == VIEW_TAG && generation >> KIND_SHIFT == 0).then_some(i)
}

/// The title released `resource`: the views naming it go stale.
pub(crate) fn forget(resource: usize) {
    WAITING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&resource);
    let mut views = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(entries) = views.by_resource.remove(&resource) else {
        return;
    };
    // Under the views' lock, after the generation is changed: a record read
    // after a count names no view this release ended at or before it.
    let mut ended = ENDED.lock().unwrap_or_else(|e| e.into_inner());
    let mut staged = Vec::new();
    for i in entries {
        let (view, generation) = views.list[i as usize].clone();
        // Entries freed through a view's other resource may hold another
        // view by now.
        if views.index.get(&view) != Some(&i) || !view.resources().contains(&resource) {
            continue;
        }
        views.index.remove(&view);
        // (Below the bits that say a record is no table entry.)
        views.list[i as usize].1 = ((generation + 1) & GENERATIONS).max(1);
        set_view_gen(i, 0);
        // The view's other resource (a counter) keeps a stale entry, which
        // `forget` of that resource skips.
        views.free.push(i);
        if ended.len() == ENDED_LOG {
            ended.pop_front();
        }
        // (The count is given under the log's lock: the log's are in order.)
        ended.push_back((ENDED_COUNT.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1, i));
        // Under the lock: a staged view made of the entry after this asks
        // for its generation and finds the new one.
        if stage::forgot(i, generation) {
            staged.push((i, generation));
        }
    }
    // `take_kept` may hold `e.kept` while locking `VIEWS` in `view_at`, so
    // entry retirement must happen after dropping `VIEWS`.
    drop(ended);
    drop(views);
    stage::retire_released(&staged);
}

/// The view the record words `i` and `generation` name: the one they hold
/// whole, or the view of entry `i` if `generation` is still its own.
fn view_at(i: u32, generation: u32) -> Option<View> {
    match generation >> KIND_SHIFT {
        0 => {
            let views = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
            let (view, current) = views.list.get(i as usize)?;
            (*current == generation).then(|| view.clone())
        }
        CONSTANT => Some(constant_of(i, generation)),
        PLACED | MIP => placed_of(i, generation),
        _ => None,
    }
}

/// [`view_at`], with what keeps the title's object the view is of for as long
/// as the caller reads it. The makings of slots on threads of ours (the
/// pre-resolve worker, a submission, its drain) stand behind no use of the
/// title's: it may release the object meanwhile. `None` too for a view whose
/// object the title let go of, whose end ([`forget`]) waits for the lock.
fn view_held(i: u32, generation: u32) -> Option<(View, Option<crate::resource::Pinned>)> {
    if generation >> KIND_SHIFT != 0 {
        return view_at(i, generation).map(|view| (view, None));
    }
    // Under the views' lock: a resource's views end before it is freed.
    let views = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
    let (view, _) = views.list.get(i as usize).filter(|(_, current)| *current == generation)?;
    let [object, _] = view.resources();
    let pin = if crate::resource::plausible_object(object) {
        Some(crate::resource::pin_listed(object)?)
    } else {
        None
    };
    let view = view.clone();
    drop(views);
    #[cfg(test)]
    if let Some(found) = VIEW_FOUND.take() {
        found();
    }
    Some((view, pin))
}

#[cfg(test)]
thread_local! {
    /// Run once, when this thread has found a view and is about to read its
    /// object ([`view_held`]).
    static VIEW_FOUND: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

/// Diagnostics: what the record at a handle names ([`named`]).
#[cfg(feature = "diagnostics")]
pub(crate) enum Named {
    /// The handle is no slot of a shader-visible view heap.
    Outside,
    /// No record of ours: the record's first word (0 from the title's free
    /// of the slot until its pool has it back, `crate::slotfree`).
    None(u32),
    /// A record of a view that has ended (its resource was released).
    Ended,
    View(View),
}

/// Diagnostics: what the record at `handle` names, for a reader of slot
/// numbers the title wrote into data (`crate::tableslots`).
#[cfg(feature = "diagnostics")]
pub(crate) fn named(handle: u64) -> Named {
    if !shader_slot(handle).is_some_and(|(heap, _)| !heap.samplers()) {
        return Named::Outside;
    }
    let [tag, i, generation] = read_record::<3>(handle);
    if tag != VIEW_TAG {
        return Named::None(tag);
    }
    view_at(i, generation).map_or(Named::Ended, Named::View)
}

/// The view recorded at `handle`, if one is (and its resource is alive).
pub(crate) fn view(handle: u64) -> Option<View> {
    if handle == 0 {
        return None;
    }
    let [tag, i, generation] = read_record::<3>(handle);
    if tag != VIEW_TAG {
        return None;
    }
    view_at(i, generation)
}

/// The address in the record words `i` and `generation`, if they name a
/// view of placed memory whole ([`placed_words`]).
pub(crate) fn placed_address(i: u32, generation: u32) -> Option<u64> {
    (generation >> KIND_SHIFT == PLACED).then(|| payload(i, generation) & ((1 << PLACED_ADDRESS_BITS) - 1))
}

/// A view's record as [`write_words`] wrote it into its 32-byte slot: the
/// words `i` and `generation`, and the five after them. Those carry the
/// staging slot of the host view of a view of per-frame memory, made when
/// the title made the view, or the address and length of the bytes of the
/// fed heap such a view reads (no host view made), or the entry of a shader
/// view of a placed texture or a mip handle (`stage::carry`), for a bind to
/// name without a lookup; zero for any other view. The title's table fill copies a slot's
/// 32 bytes whole (`descriptor_table_fill`) and its device calls copy slots
/// whole ([`copy_simple`]); bytes 12 to 32 are the layer's alone.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Record {
    pub(crate) i: u32,
    pub(crate) generation: u32,
    pub(crate) carried: [u32; 5],
}

/// Decoded classification of a 32-byte view descriptor slot snapshot
/// ([`read_slot`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SlotKind {
    /// A constant buffer view encoded whole in the record (`address`, `size`).
    Constant(u64, u32),
    /// Any valid non-constant view record (staged, placed, mip, or table entry).
    Staged(Record),
    /// No valid view record (`tag != VIEW_TAG`, or a null handle).
    Other,
}

/// One torn-free 32-byte snapshot of a view descriptor slot ([`read_slot`]):
/// its raw words (for carry comparison) and its decoded [`SlotKind`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SlotRead {
    pub(crate) raw: [u64; 4],
    pub(crate) kind: SlotKind,
}

/// Decodes an 8-word view slot snapshot into its raw `[u64; 4]` words and
/// [`SlotKind`].
fn decode_slot(words: [u32; 8]) -> SlotRead {
    const _: () = assert!(cfg!(target_endian = "little"));
    let [tag, i, generation, a, b, c, d, e] = words;
    let raw = [
        u64::from(tag) | u64::from(i) << 32,
        u64::from(generation) | u64::from(a) << 32,
        u64::from(b) | u64::from(c) << 32,
        u64::from(d) | u64::from(e) << 32,
    ];
    let kind = if tag != VIEW_TAG {
        SlotKind::Other
    } else if generation >> KIND_SHIFT == CONSTANT {
        let (address, size) = constant_parts(i, generation);
        SlotKind::Constant(address, size)
    } else {
        SlotKind::Staged(Record { i, generation, carried: [a, b, c, d, e] })
    };
    SlotRead { raw, kind }
}

/// Reads a view descriptor slot in one [`read_record`] seqlock snapshot,
/// returning both its raw 32 bytes (`[u64; 4]`) and its decoded [`SlotKind`].
pub(crate) fn read_slot(handle: u64) -> SlotRead {
    if handle == 0 {
        return SlotRead { raw: [0; 4], kind: SlotKind::Other };
    }
    decode_slot(read_record::<8>(handle))
}

/// The view named by a previously read [`Record`], without re-reading
/// descriptor memory.
#[cfg(test)]
pub(crate) fn record_view(record: Record) -> Option<View> {
    view_at(record.i, record.generation)
}

/// The record at `handle` (a slot of a view heap), if it names a view that
/// is no constant buffer view (those name host memory of the draw's own):
/// what a staged view is found by (`stage`).
pub(crate) fn staged_record(handle: u64) -> Option<Record> {
    // (The handle is a view's descriptor slot the title passes back, 32
    // bytes.)
    let [tag, i, generation, a, b, c, d, e] = read_record::<8>(handle);
    (tag == VIEW_TAG && generation >> KIND_SHIFT != CONSTANT).then_some(Record { i, generation, carried: [a, b, c, d, e] })
}

/// Decoded contents of a single torn-free 32-byte slot snapshot (`read_record::<8>`),
/// avoiding repeated seqlock reads when `stand`/`list_entry` inspect carried bytes,
/// staged records, and constant buffer views from the same slot.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum DecodedRecord {
    /// No valid `VIEW_TAG` record in the slot.
    None,
    /// Constant buffer view decoded directly from `(i, generation)` without a
    /// second `read_record` or `VIEWS` lock.
    Constant(u64, u32),
    /// Non-constant view record (table entry, placed view, or mip view).
    Staged(Record),
}

/// Pure decode of an 8-word descriptor slot snapshot.
#[inline]
pub(crate) fn decode_record(words: [u32; 8]) -> DecodedRecord {
    let [tag, i, generation, a, b, c, d, e] = words;
    if tag != VIEW_TAG {
        return DecodedRecord::None;
    }
    if generation >> KIND_SHIFT == CONSTANT {
        match constant_of(i, generation) {
            View::Constant(address, size) => DecodedRecord::Constant(address, size),
            _ => unreachable!("constant_of always returns View::Constant"),
        }
    } else {
        DecodedRecord::Staged(Record { i, generation, carried: [a, b, c, d, e] })
    }
}

/// Reads a 32-byte descriptor slot once under the seqlock and decodes it.
#[inline]
pub(crate) fn read_decoded_record(handle: u64) -> DecodedRecord {
    decode_record(read_record::<8>(handle))
}

/// Decodes a little-endian `[u64; 4]` 32-byte descriptor snapshot directly
/// without re-reading title memory.
#[inline(always)]
pub(crate) fn decode_raw_u64(raw: [u64; 4]) -> DecodedRecord {
    decode_record([
        raw[0] as u32,
        (raw[0] >> 32) as u32,
        raw[1] as u32,
        (raw[1] >> 32) as u32,
        raw[2] as u32,
        (raw[2] >> 32) as u32,
        raw[3] as u32,
        (raw[3] >> 32) as u32,
    ])
}

/// Reads a 32-byte descriptor slot once under the seqlock, returning both its
/// raw `[u64; 4]` representation (little-endian, matching unaligned `[u64; 4]`
/// reads) and its decoded view record.
#[inline]
pub(crate) fn read_words_and_decode(handle: u64) -> ([u64; 4], DecodedRecord) {
    let w = read_record::<8>(handle);
    let raw = [
        u64::from(w[0]) | (u64::from(w[1]) << 32),
        u64::from(w[2]) | (u64::from(w[3]) << 32),
        u64::from(w[4]) | (u64::from(w[5]) << 32),
        u64::from(w[6]) | (u64::from(w[7]) << 32),
    ];
    (raw, decode_record(w))
}

/// Resolves the [`View`] of an already-decoded [`Record`] without re-reading
/// title memory (exact equivalent of [`view`] when the record is non-constant).
#[inline]
pub(crate) fn view_of_record(r: &Record) -> Option<View> {
    view_at(r.i, r.generation)
}

/// A description of `N` words, if the title passes one.
fn words<const N: usize>(desc: *const [u32; N]) -> Option<[u32; N]> {
    // SAFETY: the title passes a description or null.
    (!desc.is_null()).then(|| unsafe { desc.read_unaligned() })
}

/// Device method.
///
/// A null `desc` writes a null CBV (`Constant(0, 0)`), matching D3D12's
/// `CreateConstantBufferView` with a null description so a stale view does
/// not linger when a descriptor slot is reused.
pub(crate) extern "system" fn create_cbv(_: This, desc: *const [u32; 4], handle: u64) {
    let _zone = xiaohu_tracy::zone_fine!("views: the title creates a view");
    crate::list::thin_before_view_write(handle, 32);
    let fast_cache = crate::perf_flags::desc_placed_cache_fast();
    let (address, size) = if fast_cache {
        if desc.is_null() {
            (0, 0)
        } else {
            // SAFETY: non-null `D3D12_CONSTANT_BUFFER_VIEW_DESC` (16 bytes; first 12 are address + size).
            let raw = unsafe { desc.cast::<[u32; 3]>().read_unaligned() };
            (u64::from(raw[0]) | u64::from(raw[1]) << 32, raw[2])
        }
    } else {
        match words(desc) {
            Some([lo, hi, size, _]) => (u64::from(lo) | u64::from(hi) << 32, size),
            None => (0, 0),
        }
    };
    let mode = crate::perf_flags::fast_placed_view();
    if mode != crate::perf_flags::SwitchMode::Off && handle != 0 {
        if let Some([i, generation]) = constant_words(address, size) {
            let in_sh = if fast_cache {
                in_shader_heap_fast_cell(handle)
            } else {
                in_shader_heap_fast(handle)
            };
            if mode == crate::perf_flags::SwitchMode::On {
                write_words(handle, i, generation, Some([0; 5]));
                if in_sh {
                    mirror(handle, host::By::Write);
                }
                return;
            }
            // Verify mode: run old path, compare 8 words and shader-heap check.
            let expected = [VIEW_TAG, i, generation, 0, 0, 0, 0, 0];
            record(handle, View::Constant(address, size));
            let actual = read_record::<8>(handle);
            let actual_sh = shader_slot(handle).is_some();
            if actual == expected && actual_sh == in_sh {
                crate::indirect_prof::note_ok(crate::indirect_prof::VerifySwitch::FastPlacedView);
            } else {
                crate::indirect_prof::note_diff(
                    crate::indirect_prof::VerifySwitch::FastPlacedView,
                    format_args!("cbv mismatch: actual={actual:?} expected={expected:?} sh=({actual_sh},{in_sh})"),
                );
            }
            return;
        }
    }
    record(handle, View::Constant(address, size));
}

/// Device method.
pub(crate) extern "system" fn create_srv(
    _: This,
    resource: This,
    desc: *const [u32; 10],
    handle: u64,
) {
    let _zone = xiaohu_tracy::zone_fine!("views: the title creates a view");
    crate::list::thin_before_view_write(handle, 32);
    record(handle, View::Shader(resource as usize, words(desc)));
}

/// Device method.
pub(crate) extern "system" fn create_uav(
    _: This,
    resource: This,
    counter: This,
    desc: *const [u32; 10],
    handle: u64,
) {
    let _zone = xiaohu_tracy::zone_fine!("views: the title creates a view");
    crate::list::thin_before_view_write(handle, 32);
    let view = View::Unordered(resource as usize, counter as usize, words(desc));
    record(handle, view);
}

/// Device methods 0x230 and 0x238: shader resource and unordered access
/// views of memory the title placed itself, `(resource desc, view desc,
/// handle)`.
pub(crate) extern "system" fn create_placed_srv(
    _: This,
    resource: *const [u32; 14],
    desc: *const [u32; 16],
    handle: u64,
) {
    let _zone = xiaohu_tracy::zone_fine!("views: the title creates a view");
    crate::list::thin_before_view_write(handle, 32);
    let Some(mut raw_res) = words(resource) else { return };
    let Some(raw_desc) = words(desc) else { return };
    let mode = crate::perf_flags::fast_placed_view();
    let fast_norm = crate::perf_flags::placed_srv_fast_norm();
    let fast_cache = crate::perf_flags::desc_placed_cache_fast();
    let mut pre_norm_view: Option<[u32; 10]> = None;
    if fast_norm || fast_cache {
        raw_res[1] = 0;
        raw_res[13] = 0;
    }
    if mode != crate::perf_flags::SwitchMode::Off && handle != 0 && raw_res[0] == 1 {
        let address = u64::from(raw_desc[10]) | u64::from(raw_desc[11]) << 32;
        if !crate::mips::is_handle(address) && address >> PLACED_ADDRESS_BITS == 0 {
            let found = if fast_cache {
                let norm_view = normalize_placed_srv_view_fast(&raw_desc);
                pre_norm_view = Some(norm_view);
                lookup_placed_srv_fast_2way(&raw_res, &norm_view, handle)
            } else if fast_norm {
                let norm_view = normalize_placed_srv_view_fast(&raw_desc);
                pre_norm_view = Some(norm_view);
                lookup_placed_srv_fast_parts(&raw_res, &norm_view, handle)
            } else {
                let res_key = crate::resource::placed_desc_key(&raw_res);
                let norm_view = normalize_placed_view_desc(false, &raw_desc);
                let shape: Shape = (false, res_key, norm_view);
                lookup_placed_srv_fast(&shape, handle)
            };
            if let Some((shape_n, Some((byte_offset, len, width)), in_sh)) = found {
                if !crate::pieces::holds(address, 1) {
                    let read = address.checked_add(byte_offset).unwrap_or(u64::MAX);
                    if crate::heapfeed::holds_pair(address, width, read, u64::from(len)) {
                        let [i, generation] = placed_words(shape_n, address);
                        let carried = stage::bytes_words_for(i, generation, read, len);
                        if mode == crate::perf_flags::SwitchMode::On {
                            write_words(handle, i, generation, Some(carried));
                            if in_sh {
                                remake_now(handle, host::By::Write);
                            }
                            return;
                        }
                        // Verify mode: execute old path, compare 8 words and shader-heap check.
                        let expected = [
                            VIEW_TAG, i, generation,
                            carried[0], carried[1], carried[2], carried[3], carried[4],
                        ];
                        let res_key = if fast_norm || fast_cache {
                            raw_res
                        } else {
                            crate::resource::placed_desc_key(&raw_res)
                        };
                        let norm_desc = normalize_placed_desc(false, &raw_desc);
                        let view = View::Placed(false, res_key, norm_desc);
                        #[cfg(feature = "diagnostics")]
                        crate::texevents::left(&view);
                        placed_record(handle, view);
                        let actual = read_record::<8>(handle);
                        let actual_sh = shader_slot(handle).is_some();
                        if actual == expected && actual_sh == in_sh {
                            crate::indirect_prof::note_ok(crate::indirect_prof::VerifySwitch::FastPlacedView);
                        } else {
                            crate::indirect_prof::note_diff(
                                crate::indirect_prof::VerifySwitch::FastPlacedView,
                                format_args!(
                                    "placed_srv mismatch: actual={actual:?} expected={expected:?} sh=({actual_sh},{in_sh})"
                                ),
                            );
                        }
                        return;
                    }
                }
            }
        }
    }
    let resource = if fast_norm || fast_cache {
        raw_res
    } else {
        crate::resource::placed_desc_key(&raw_res)
    };
    let desc = if let Some(nv) = pre_norm_view {
        let mut out = [0u32; 16];
        out[..10].copy_from_slice(&nv);
        out[10] = raw_desc[10];
        out[11] = raw_desc[11];
        out
    } else {
        normalize_placed_desc(false, &raw_desc)
    };
    // A mip handle where the address was: the view of the handle's
    // texture (`crate::mips`; the title's view writers call it directly).
    if crate::mips::is_handle(u64::from(desc[10]) | u64::from(desc[11]) << 32) {
        crate::mips::view_of(&resource, &desc, handle, true);
        return;
    }
    let view = View::Placed(false, resource, desc);
    // A texture of `crate::texevents`: its levels go up now, and the
    // slot is made after their copy, at the next submission.
    if crate::texevents::takes(&view) {
        crate::texevents::placed(&view);
        if handle != 0 {
            event_record(handle, view);
        }
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::texevents::left(&view);
    placed_record(handle, view);
}

/// The record of `view`, a view of a mip handle (`crate::mips`), written at
/// the title slot `handle`, as a texture event's ([`event_record`]).
pub(crate) fn write_mip_view(handle: u64, view: View) {
    event_record(handle, view);
}

/// The record of a texture event's `view` (a placed texture of
/// `crate::texevents`, [`create_placed_srv`], or a view of a mip handle,
/// [`write_mip_view`]) written at the title slot `handle`, its slot made at
/// the next drain after the texture's copies, or before that by the
/// slot-upkeep worker if those have run already ([`upkeep`]).
///
/// The record is the slot's own (`crate::texevents::slot_writing`): a
/// making judges a record of the registry by whether it is the slot's own
/// or copied into it (`crate::texevents::hold`), and so the record it reads
/// and the slot's own record it compares with must be of one time. Every
/// making holds its host heap's lock over the slot's records
/// (`host::HostHeap::mirror_by`) from its read of the record to the end of
/// its judgement; the record and its note as the slot's own are written
/// under that lock ([`apart_from_makings`]), so a making reads both before
/// the write or both after it.
fn event_record(handle: u64, view: View) {
    if handle == 0 {
        return;
    }
    let host = view.clone();
    let [i, generation] = words_for(view);
    let carried = stage::carry(&host, i, generation);
    #[cfg(feature = "diagnostics")]
    RECORDS[EVENT_WRITES].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    apart_from_makings(handle, || {
        crate::texevents::slot_writing(handle, u64::from(generation) << 32 | u64::from(i));
        write_words(handle, i, generation, Some(carried));
    });
    // Queued to drain via `mirror_now` -> `remake_now`, which forces an
    // unconditional remake after the texture's copies run so a newly placed
    // streamed texture sharing a normalized record key with a lingering
    // released texture is never skipped (matching `placed_record`).
    // (The drain first: the worker's making is in addition to its.)
    crate::texevents::slot_written(handle);
    // Only with a host heap there: before it nothing can be made ahead, and no
    // worker is started for it.
    if shader_slot(handle).is_some_and(|(heap, _)| heap.host.get().is_some()) {
        upkeep::written(handle);
    }
}

/// Runs `f`, a write at `handle`, while no making of the slot's host slot
/// runs: under its host heap's lock over the slots' records
/// (`host::HostHeap::apart`), or, before the host heap is made, under the
/// lock its making replays the slots written by then under ([`Heap::host`]).
/// `f` may take the texture registry's lock (after those, as every making
/// does) and no lock of this module's.
fn apart_from_makings<R>(handle: u64, f: impl FnOnce() -> R) -> R {
    let Some((heap, index)) = shader_slot(handle) else {
        return f();
    };
    if let Some(host) = heap.host.get() {
        return host.apart(index, f);
    }
    let pending = heap.pending.lock().unwrap_or_else(|e| e.into_inner());
    match heap.host.get() {
        Some(host) => {
            drop(pending);
            host.apart(index, f)
        }
        None => f(),
    }
}

pub(crate) extern "system" fn create_placed_uav(
    _: This,
    resource: *const [u32; 14],
    desc: *const [u32; 16],
    handle: u64,
) {
    let _zone = xiaohu_tracy::zone_fine!("views: the title creates a view");
    crate::list::thin_before_view_write(handle, 32);
    if let (Some(resource), Some(desc)) = (words(resource), words(desc)) {
        let resource = crate::resource::placed_desc_key(&resource);
        let desc = normalize_placed_desc(true, &desc);
        placed_record(handle, View::Placed(true, resource, desc));
    }
}

/// [`record`] of a view of placed memory: a view of per-frame memory has
/// its host view made now, by the calling thread, and its record carries
/// the slot, or it reads bytes of the fed heap and its record carries their
/// place ([`Record::carried`], `stage::carry`).
fn placed_record(handle: u64, view: View) {
    if handle == 0 {
        return;
    }
    let host = view.clone();
    let [i, generation] = words_for(view);
    let carried = stage::carry(&host, i, generation);
    write_words(handle, i, generation, Some(carried));
    // With placed view padding normalized (`shape_of`), a view of a texture
    // placed where one of the same shape was gets the record that view had,
    // so the slot would be taken for unchanged and keep the old texture's
    // copy, which the old texture's release then makes null (black textures
    // until something remakes the slot). Always remake the shader-visible
    // host slot on create (or queue in `pending` before the host heap exists).
    remake_now(handle, host::By::Write);
}

/// Device method.
pub(crate) extern "system" fn create_sampler(_: This, desc: *const [u32; 13], handle: u64) {
    if let Some(desc) = words(desc) {
        record(handle, View::Sampler(desc));
    }
}

/// Device method 0x1e8.
pub(crate) extern "system" fn create_sampler_x(_: This, desc: *const [u32; 27], handle: u64) {
    if let Some(desc) = words(desc) {
        record(handle, View::ConsoleSampler(desc));
    }
}

/// Device method: `count` descriptors of `kind` from `src` to `dst`.
pub(crate) extern "system" fn copy_simple(_: This, count: u32, dst: u64, src: u64, kind: u32) {
    let _zone = xiaohu_tracy::zone_fine!("views: the title copies views");
    let step = u64::from(increment(kind).unwrap_or(0));
    let len = u64::from(count) * step;
    if dst == 0 || src == 0 {
        return;
    }
    // `XIAOHU_THIN_LISTS`: draws recorded before this write into a
    // persistent table are translated first, reading it as it was.
    if kind == VIEWS_KIND {
        crate::list::thin_before_view_write(dst, len);
    }
    let mode = crate::perf_flags::fast_view_copy();
    if mode != crate::perf_flags::SwitchMode::Off && count > 0 && step > 0 {
        let dst_range = shader_slot(dst).filter(|(heap, _)| dst.saturating_add(len) <= heap.end());
        if mode == crate::perf_flags::SwitchMode::On {
            let back = dst > src && dst < src + len;
            let mut any_changed = false;
            let fast_host = dst_range.and_then(|(heap, base_idx)| {
                heap.host.get().map(|h| (h, base_idx))
            });
            for k in 0..u64::from(count) {
                let slot_idx = if back { u64::from(count) - 1 - k } else { k };
                let at = slot_idx * step;
                let dst_at = dst + at;
                let src_at = src + at;
                // SAFETY: both ranges are descriptor slots the title owns.
                let same = unsafe {
                    if step == 32 {
                        (src_at as *const [u32; 8]).read_unaligned()
                            == (dst_at as *const [u32; 8]).read_unaligned()
                    } else if step == 16 {
                        (src_at as *const [u32; 4]).read_unaligned()
                            == (dst_at as *const [u32; 4]).read_unaligned()
                    } else {
                        std::slice::from_raw_parts(src_at as *const u8, step as usize)
                            == std::slice::from_raw_parts(dst_at as *const u8, step as usize)
                    }
                };
                if same {
                    if let Some((host, base_idx)) = fast_host {
                        let idx = base_idx + slot_idx as u32;
                        let [tag, i, generation] = read_record::<3>(dst_at);
                        let key = u64::from(generation) << 32 | u64::from(i);
                        if tag == VIEW_TAG && host.can_skip_same_write(idx, i, generation, key) {
                            continue;
                        }
                        host.mirror_by_discard(idx, dst_at, host::By::Write);
                    } else if dst_range.is_some() {
                        mirror(dst_at, host::By::Write);
                    }
                    continue;
                }
                any_changed = true;
                {
                    let _writing = writing(dst_at);
                    // SAFETY: both ranges are descriptor slots the title owns.
                    unsafe { std::ptr::copy(src_at as *const u8, dst_at as *mut u8, step as usize) };
                }
                if let Some((host, base_idx)) = fast_host {
                    host.mirror_by_discard(base_idx + slot_idx as u32, dst_at, host::By::Write);
                } else if dst_range.is_some() {
                    mirror(dst_at, host::By::Write);
                }
            }
            if kind == VIEWS_KIND && any_changed {
                crate::tablefill::written(dst, len);
            }
            return;
        }
        // Verify mode: for count == 1 (the 100% gameplay case), check whether
        // the fast skip prediction leaves identical slot bytes and host state.
        if count == 1 && step == 32 {
            // SAFETY: both ranges are 32-byte descriptor slots the title owns.
            let src_words = unsafe { (src as *const [u32; 8]).read_unaligned() };
            let dst_before = unsafe { (dst as *const [u32; 8]).read_unaligned() };
            let fast_host = dst_range.and_then(|(heap, base_idx)| {
                heap.host.get().map(|h| (h, base_idx))
            });
            let predicted_skip = src_words == dst_before
                && match fast_host {
                    Some((host, idx)) => {
                        let [tag, i, generation] = [dst_before[0], dst_before[1], dst_before[2]];
                        let key = u64::from(generation) << 32 | u64::from(i);
                        tag == VIEW_TAG && host.can_skip_same_write(idx, i, generation, key)
                    }
                    None => dst_range.is_none(),
                };
            let snap_before = predicted_skip
                .then(|| fast_host.and_then(|(h, idx)| h.slot_state_snapshot(idx)))
                .flatten();
            // Run the exact old path.
            {
                let _writing = writing(dst);
                // SAFETY: both ranges are descriptor slots the title owns.
                unsafe { std::ptr::copy(src as *const u8, dst as *mut u8, step as usize) };
            }
            mirror(dst, host::By::Write);
            if kind == VIEWS_KIND {
                crate::tablefill::written(dst, len);
            }
            if predicted_skip {
                let dst_after = unsafe { (dst as *const [u32; 8]).read_unaligned() };
                let snap_after = fast_host.and_then(|(h, idx)| h.slot_state_snapshot(idx));
                if dst_after == dst_before && snap_after == snap_before {
                    crate::indirect_prof::note_ok(crate::indirect_prof::VerifySwitch::FastViewCopy);
                } else {
                    crate::indirect_prof::note_diff(
                        crate::indirect_prof::VerifySwitch::FastViewCopy,
                        format_args!(
                            "copy_simple skip mismatch: bytes_eq={} snap_before={snap_before:?} snap_after={snap_after:?}",
                            dst_after == dst_before
                        ),
                    );
                }
            }
            return;
        }
    }
    // Slot by slot, each write counted in its stripe ([`writing`]); from
    // the last slot back where the destination overlaps the source past
    // its start, as a copy of the whole range would.
    let back = dst > src && dst < src + len;
    for k in 0..u64::from(count) {
        let at = (if back { u64::from(count) - 1 - k } else { k }) * step;
        let _writing = writing(dst + at);
        // SAFETY: both ranges are descriptor slots the title owns.
        unsafe { std::ptr::copy((src + at) as *const u8, (dst + at) as *mut u8, step as usize) };
    }
    for i in 0..u64::from(count) {
        mirror(dst + i * step, host::By::Write);
    }
    // The only writes into the title's persistent tables.
    if kind == VIEWS_KIND {
        crate::tablefill::written(dst, len);
    }
}

/// Device method: ranges of descriptors (start and count each) gathered
/// from the sources and scattered to the destinations, in order.
#[allow(clippy::too_many_arguments)] // the method's own arguments
pub(crate) extern "system" fn copy(
    _: This,
    dst_ranges: u32,
    dst_starts: *const u64,
    dst_sizes: *const u32,
    src_ranges: u32,
    src_starts: *const u64,
    src_sizes: *const u32,
    kind: u32,
) {
    let _zone = xiaohu_tracy::zone_fine!("views: the title copies views");
    let Some(step) = increment(kind) else {
        return;
    };
    // Each range as (start, count); a null size array means one descriptor
    // per range.
    let ranges = |n: u32, starts: *const u64, sizes: *const u32| -> Vec<(u64, u32)> {
        (0..n as usize)
            .map(|i| {
                // SAFETY: the title passes `n` starts and sizes (or null sizes).
                unsafe {
                    (
                        *starts.add(i),
                        if sizes.is_null() { 1 } else { *sizes.add(i) },
                    )
                }
            })
            .collect()
    };
    if dst_starts.is_null() || src_starts.is_null() {
        return;
    }
    let src = ranges(src_ranges, src_starts, src_sizes);
    let mut dst = ranges(dst_ranges, dst_starts, dst_sizes).into_iter();
    let (mut to, mut room) = dst.next().unwrap_or((0, 0));
    for (mut from, mut left) in src {
        while left > 0 {
            while room == 0 {
                let Some(next) = dst.next() else { return };
                (to, room) = next;
            }
            let n = left.min(room);
            copy_simple(std::ptr::null(), n, to, from, kind);
            let bytes = u64::from(n) * u64::from(step);
            (to, from, room, left) = (to + bytes, from + bytes, room - n, left - n);
        }
    }
}

/// The view recorded at `handle`, if one is.
pub(crate) fn rtv_record(handle: u64) -> Option<RtvRecord> {
    tagged_record(handle, RTV_TAG)
}

/// The depth view recorded at `handle`, if one is.
pub(crate) fn dsv_record(handle: u64) -> Option<RtvRecord> {
    tagged_record(handle, DSV_TAG)
}

fn tagged_record(handle: u64, tag: u32) -> Option<RtvRecord> {
    if handle == 0 {
        return None;
    }
    // SAFETY: the handle is a descriptor slot the title passes back.
    let record = unsafe { (handle as *const RtvRecord).read_unaligned() };
    (record.tag == tag).then_some(record)
}

/// Device method.
pub(crate) extern "system" fn create_heap(
    _: This,
    desc_ptr: *const HeapDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&desc) = (unsafe { desc_ptr.as_ref() }) else {
        return E_INVALIDARG;
    };
    let Some(size) = increment(desc.kind).map(|i| u64::from(i) * u64::from(desc.count.max(1)))
    else {
        return E_INVALIDARG;
    };
    // SAFETY: read only as a hint: a title that passes the plain
    // description has its own stack or data after it.
    let placement = unsafe { desc_ptr.add(1).cast::<Placement>().read_unaligned() };
    // shortcut: a placement is recognised by its size matching the count,
    // since the plain and extended descriptions share the slot and the
    // interface version; find the flag that tells them apart if a title
    // trips over this.
    let placed = placement.address != 0 && placement.size == size;
    tracing::debug!(?desc, placed, "descriptor heap: created");
    let (start, memory) = if placed {
        (placement.address, None)
    } else {
        match Memory::zeroed(size, 64) {
            Ok(memory) => (memory.address(), Some(memory)),
            Err(hr) => return hr,
        }
    };
    let visible = desc.shader_visible();
    let heap = Box::new(Heap {
        object: Object::new(&FUNCTIONS),
        desc,
        start,
        memory,
        host: std::sync::OnceLock::new(),
        pending: Default::default(),
    });
    if visible {
        let at = std::ptr::from_ref::<Heap>(&heap) as usize;
        shader_heaps_change(|heaps| heaps.push((start, start + size, at)));
    }
    object::hand_out(DESCRIPTOR_HEAP, heap, iid, &HEAP_IIDS, out)
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &HEAP_IIDS).then_some(this);
    object::answer(DESCRIPTOR_HEAP, iid, found, out)
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Heap>(this)
}
extern "system" fn desc(this: This, out: *mut HeapDesc) {
    if !out.is_null() {
        // SAFETY: checked non-null; the title passes room for a description.
        unsafe { out.write(heap(this).desc) };
    }
}
/// The same address for the CPU and the GPU start.
extern "system" fn start(this: This) -> u64 {
    heap(this).start
}

/// IUnknown 3, object 4, device child 1, heap 3.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<DESCRIPTOR_HEAP, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    f[8] = desc as *const (); // 0x40
    f[9] = start as *const (); // 0x48 CPU
    f[10] = start as *const (); // 0x50 GPU
    Table(f)
};

/// A heap the title releases stays until the readings of its slots are over.
#[cfg(test)]
mod slot_reading_tests {
    use super::{SlotReading, registered_test_view_heap, shader_slot, wait_for_slot_readers};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    #[test]
    fn a_heap_outlives_the_readings_that_found_it() {
        crate::host::alone_in_process::alone(module_path!(), "a_heap_outlives_the_readings_that_found_it", &[], || {
            const BOUND: Duration = Duration::from_secs(60);
            let (made, get) = mpsc::channel();
            let (ended, end) = mpsc::channel();
            let (go, start) = mpsc::channel::<()>();
            let title = std::thread::spawn(move || {
                let heap = registered_test_view_heap();
                made.send(heap.start).unwrap();
                start.recv().unwrap();
                drop(heap);
                ended.send(()).unwrap();
            });
            let handle = get.recv_timeout(BOUND).unwrap();
            let outer = SlotReading::begin();
            // One in another, as a making reads a slot of its own.
            let inner = SlotReading::begin();
            assert!(shader_slot(handle).is_some());
            go.send(()).unwrap();
            let began = Instant::now();
            while shader_slot(handle).is_some() {
                assert!(began.elapsed() < BOUND, "the heap never left the list");
                std::thread::yield_now();
            }
            // Out of the list, and there: its end waits for both readings.
            drop(inner);
            assert!(end.recv_timeout(Duration::from_millis(50)).is_err(), "the heap ended under a reading");
            assert!(!wait_for_slot_readers(Duration::ZERO));
            drop(outer);
            end.recv_timeout(BOUND).unwrap();
            title.join().unwrap();
            assert!(wait_for_slot_readers(Duration::ZERO));
        });
    }
}

/// The slot-upkeep worker's word, its queue and its line.
#[cfg(test)]
mod upkeep_tests {
    use super::upkeep::{Handed, LANDED, LANDINGS, PLACES, WRITTEN, next, post, text};
    use std::cell::Cell;
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    /// Bounds a failure only: a test that passes waits for nothing this long.
    const BOUND: Duration = Duration::from_secs(60);

    /// What is posted while the worker is awake is taken together, with no
    /// wake-up; asleep, the first post wakes it and the next ones do not.
    #[test]
    fn a_sleeping_worker_is_woken_once_and_an_awake_one_never() {
        let word = AtomicU32::new(0);
        let wakes = Cell::new(0);
        let wake = || wakes.set(wakes.get() + 1);
        post(&word, WRITTEN, wake);
        post(&word, LANDED, wake);
        post(&word, WRITTEN, wake);
        assert_eq!(next(&word, || panic!("something is posted: no sleep")), WRITTEN | LANDED);
        assert_eq!(wakes.get(), 0, "awake");

        // Asleep: woken for nothing once, then posted to.
        let mut parks = 0;
        let taken = next(&word, || {
            parks += 1;
            if parks == 2 {
                post(&word, LANDED, wake);
                post(&word, WRITTEN, wake);
                post(&word, LANDED, wake);
            }
        });
        assert_eq!((taken, parks, wakes.get()), (WRITTEN | LANDED, 2, 1));
        // Taken whole: the next post finds a worker that has to be awake.
        post(&word, LANDED, wake);
        assert_eq!((next(&word, || panic!("posted")), wakes.get()), (LANDED, 1));
    }

    /// Threads that hand slots over as fast as they can, with the operating
    /// system's park: the worker gets each slot that was taken in.
    #[test]
    fn every_slot_taken_in_reaches_the_worker() {
        const THREADS: u64 = 3;
        const EACH: u64 = 1000;
        let shared = Arc::new((AtomicU32::new(0), Mutex::new(Handed::new())));
        let (got, gets) = mpsc::channel();
        let worker = {
            let shared = Arc::clone(&shared);
            std::thread::spawn(move || {
                let (mut slots, mut all) = (Vec::new(), Vec::new());
                while all.len() < (THREADS * EACH) as usize {
                    assert_eq!(next(&shared.0, std::thread::park), WRITTEN);
                    shared.1.lock().unwrap().take(&mut slots);
                    all.extend_from_slice(&slots);
                }
                got.send(all).unwrap();
            })
        };
        // (They all fit: none is turned away, however slow the worker.)
        assert!((THREADS * EACH) as usize <= PLACES);
        for n in 0..THREADS {
            let (shared, worker) = (Arc::clone(&shared), worker.thread().clone());
            std::thread::spawn(move || {
                for i in 0..EACH {
                    assert!(shared.1.lock().unwrap().push(n * EACH + i));
                    post(&shared.0, WRITTEN, || worker.unpark());
                }
            });
        }
        let mut all = gets.recv_timeout(BOUND).expect("the worker gets every slot");
        all.sort_unstable();
        assert!(all.iter().copied().eq(0..THREADS * EACH));
    }

    /// A full queue turns a slot away and counts it, and takes slots in again
    /// once the worker has taken what is there.
    #[test]
    fn a_slot_past_the_places_is_left_to_the_drain_and_counted() {
        let mut handed = Handed::new();
        assert!((0..PLACES as u64).all(|handle| handed.push(handle)));
        assert!(!handed.push(7) && !handed.push(8));
        assert_eq!((handed.taken_in, handed.no_place), (PLACES as u64, 2));
        let mut slots = vec![99];
        handed.take(&mut slots);
        assert!(slots.iter().copied().eq(0..PLACES as u64), "those taken in, and no others");
        assert!(handed.push(9));
        handed.take(&mut slots);
        assert_eq!(slots, [9]);
        assert_eq!((handed.taken_in, handed.no_place), (PLACES as u64 + 1, 2));
    }

    #[test]
    fn the_line_tells_what_was_left_to_the_submitting_thread() {
        let text = text(50, 3, [40, 6], 2);
        assert!(text.contains("50 written slots handed to the worker, 40 of them made ahead of the drain"), "{text}");
        assert!(text.contains("6 held slots made after a landing"), "{text}");
        assert!(text.ends_with("3 written slots past the queue's 4096 places, 2 freed slots pushed late"), "{text}");
    }

    /// A landing wakes the worker for a held slot or a freed one that waits,
    /// and for nothing else. (Both are the run's: no other test has any while
    /// this one has the lock.)
    #[test]
    fn a_landing_with_nothing_held_or_waiting_wakes_nobody() {
        let _holds = crate::texevents::HOLDS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let passed_on = || {
            let before = LANDINGS.load(Relaxed);
            super::wake_slot_upkeep_after_landing();
            LANDINGS.load(Relaxed) - before
        };
        assert!(!crate::texevents::any_held() && !crate::slotfree::any_waiting());
        assert_eq!(passed_on(), 0);
        crate::texevents::test_holding(|| assert_eq!(passed_on(), 1, "a slot is held"));
        assert_eq!(passed_on(), 0);
        crate::slotfree::test_waiting(|| assert_eq!(passed_on(), 1, "a freed slot waits"));
        assert_eq!(passed_on(), 0);
    }

    /// A slot in no heap, as one whose heap is gone, is not made, and its
    /// memory is not looked at (there is none at this address).
    #[test]
    fn a_slot_in_no_heap_is_skipped() {
        assert!(!super::make_ahead(0x10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn views() -> Views {
        Views {
            list: Vec::new(),
            index: std::collections::BTreeMap::new(),
            by_resource: std::collections::BTreeMap::new(),
            free: Vec::new(),
            ownerless: std::collections::VecDeque::new(),
            asked_again: Vec::new(),
            shapes: 0,
        }
    }

    /// A view with no resource, told apart by `n`.
    fn ownerless(n: u64) -> View {
        View::Constant(0x1_0000 + n * 256, 256)
    }

    fn kept(views: &Views, n: u64) -> bool {
        views.index.contains_key(&ownerless(n))
    }

    #[test]
    fn unlimited_hits_do_not_allocate_second_chance_bits() {
        let mut v = views();
        for n in 0..130 {
            let words = v.entry_kept(ownerless(n), 0);
            assert_eq!(v.entry_kept(ownerless(n), 0), words);
        }
        assert_eq!(v.ownerless.len(), 130);
        assert_eq!(v.asked_again.capacity(), 0);
    }

    #[test]
    fn past_the_cap_the_oldest_view_not_asked_for_again_goes() {
        let mut v = views();
        for n in 0..4 {
            v.entry_kept(ownerless(n), 4);
        }
        // View 0 is asked for again (the title came back to it); then a
        // fifth is made: view 1, the oldest not asked for again, goes.
        v.entry_kept(ownerless(0), 4);
        v.entry_kept(ownerless(4), 4);
        assert!(kept(&v, 0), "a view asked for again keeps its entry");
        assert!(!kept(&v, 1));
        assert!((2..5).all(|n| kept(&v, n)));
        assert_eq!(v.ownerless.len(), 4);
    }

    #[test]
    fn a_second_chance_is_used_up_when_not_asked_for_again() {
        let mut v = views();
        for n in 0..4 {
            v.entry_kept(ownerless(n), 4);
        }
        v.entry_kept(ownerless(0), 4);
        // Four new views: view 0 is passed over once, then goes in its turn.
        for n in 4..8 {
            v.entry_kept(ownerless(n), 4);
        }
        assert!(!kept(&v, 0));
        assert!((4..8).all(|n| kept(&v, n)));
        assert_eq!(v.ownerless.len(), 4);
    }

    #[test]
    fn every_view_asked_for_again_still_keeps_the_cap() {
        let mut v = views();
        for n in 0..4 {
            v.entry_kept(ownerless(n), 4);
        }
        for n in 0..4 {
            v.entry_kept(ownerless(n), 4);
        }
        v.entry_kept(ownerless(4), 4);
        assert_eq!(v.ownerless.len(), 4);
        assert_eq!((0..5).filter(|&n| kept(&v, n)).count(), 4);
        // All were passed over once; the oldest of them went.
        assert!(!kept(&v, 0) && kept(&v, 4));
    }

    #[test]
    fn a_freed_entry_made_again_for_another_view_starts_without_a_chance() {
        let mut v = views();
        for n in 0..2 {
            v.entry_kept(ownerless(n), 2);
        }
        v.entry_kept(ownerless(1), 2);
        // View 0 goes; its entry is made again for view 2.
        v.entry_kept(ownerless(2), 2);
        assert!(!kept(&v, 0));
        let [i, _] = v.entry_kept(ownerless(3), 2);
        // View 1 had a chance (passed over), view 2 had none: view 2 went
        // now, and view 3 took its freed entry.
        assert!(kept(&v, 1) && !kept(&v, 2) && kept(&v, 3));
        assert_eq!(v.list[i as usize].0, ownerless(3));
    }
    #[test]
    fn fill_line_is_due_once_per_interval() {
        let next = std::sync::atomic::AtomicU64::new(0);
        assert!(due(&next, 10, 300_000));
        assert!(!due(&next, 10, 300_000));
        assert!(!due(&next, 300_009, 300_000));
        assert!(due(&next, 300_010, 300_000));
        assert!(!due(&next, 300_011, 300_000));
    }

    #[test]
    fn fill_text_names_counts_and_cap() {
        let full = fill_text(SHAPES as u64, 1 << 20, 1 << 20, 42);
        assert!(full.contains(&format!("shapes {SHAPES} of {SHAPES} (100.0%)")), "{full}");
        assert!(full.contains("entries without a resource 1048576 (cap 1048576)"), "{full}");
        assert!(full.ends_with("since the last line: 42"), "{full}");
        let empty = fill_text(0, 0, 0, 0);
        assert!(empty.contains("(0.0%)") && empty.contains("(no cap)"), "{empty}");
    }

    #[test]
    fn shape_of_normalizes_srv_padding_union_tails_and_console_trailer() {
        let mut resource = [0u32; 14];
        for (i, w) in resource.iter_mut().enumerate() {
            *w = 0x200 + i as u32;
        }
        let mut resource_dirty = resource;
        resource_dirty[1] = 0xAAAA_BBBB;
        resource_dirty[13] = 0xCCCC_DDDD;

        // Test every SRV dimension: verify live words preserved and padding/tails zeroed.
        let srv_cases: &[(u32, usize)] = &[
            (1, 9),   // BUFFER
            (2, 7),   // TEXTURE1D
            (3, 9),   // TEXTURE1DARRAY
            (4, 8),   // TEXTURE2D
            (5, 10),  // TEXTURE2DARRAY
            (6, 4),   // TEXTURE2DMS
            (7, 6),   // TEXTURE2DMSARRAY
            (8, 7),   // TEXTURE3D
            (9, 7),   // TEXTURECUBE
            (10, 9),  // TEXTURECUBEARRAY
            (11, 6),  // RTAS
        ];
        for &(dim, live_end) in srv_cases {
            let mut d1 = [0u32; 16];
            for (i, w) in d1.iter_mut().enumerate() {
                *w = 0x300 + i as u32;
            }
            d1[1] = dim;
            d1[10] = 0x1234_5678;
            d1[11] = 0x0000_0001;

            let mut d2 = d1;
            d2[3] = 0xDEAD_BEEF; // SRV alignment gap
            for w in &mut d2[live_end..10] {
                *w = 0xBAAD_F00D; // unused union tail
            }
            d2[12..16].fill(0xFEFE_FEFE); // console trailer

            let (s1, a1) = shape_of(false, &resource, &d1);
            let (s2, a2) = shape_of(false, &resource_dirty, &d2);
            assert_eq!(s1, s2, "SRV dim {dim} shapes must match across garbage padding");
            assert_eq!(a1, 0x0000_0001_1234_5678);
            assert_eq!(a1, a2);
            assert_eq!(s1.1[1], 0);
            assert_eq!(s1.1[13], 0);
            assert_eq!(s1.2[0], d1[0]);
            assert_eq!(s1.2[1], dim);
            assert_eq!(s1.2[2], d1[2]);
            assert_eq!(s1.2[3], 0, "SRV dim {dim} word 3 padding must be 0");
            for i in 4..live_end {
                assert_eq!(s1.2[i], d1[i], "SRV dim {dim} live word {i} must be preserved");
            }
            for i in live_end..10 {
                assert_eq!(s1.2[i], 0, "SRV dim {dim} tail word {i} must be 0");
            }
        }
    }

    #[test]
    fn shape_of_normalizes_uav_union_tails_without_touching_word3() {
        let resource = [1u32; 14];
        let uav_cases: &[(u32, usize)] = &[
            (1, 9), // BUFFER (FirstElement is words 2 & 3!)
            (2, 3), // TEXTURE1D
            (3, 5), // TEXTURE1DARRAY
            (4, 4), // TEXTURE2D
            (5, 6), // TEXTURE2DARRAY
            (6, 2), // TEXTURE2DMS
            (7, 4), // TEXTURE2DMSARRAY
            (8, 5), // TEXTURE3D
        ];
        for &(dim, live_end) in uav_cases {
            let mut d1 = [0u32; 16];
            for (i, w) in d1.iter_mut().enumerate() {
                *w = 0x400 + i as u32;
            }
            d1[1] = dim;
            d1[10] = 0x8000_0000;
            d1[11] = 0;

            let mut d2 = d1;
            for w in &mut d2[live_end..10] {
                *w = 0xCAFE_1234;
            }
            d2[12..16].fill(0x7777_7777);

            let (s1, a1) = shape_of(true, &resource, &d1);
            let (s2, a2) = shape_of(true, &resource, &d2);
            assert_eq!(s1, s2, "UAV dim {dim} shapes must match across garbage tails");
            assert_eq!(a1, 0x8000_0000);
            assert_eq!(a1, a2);
            assert_eq!(s1.2[0], d1[0]);
            assert_eq!(s1.2[1], dim);
            for i in 2..live_end {
                assert_eq!(s1.2[i], d1[i], "UAV dim {dim} live word {i} must be preserved");
            }
            for i in live_end..10 {
                assert_eq!(s1.2[i], 0, "UAV dim {dim} tail word {i} must be 0");
            }
        }
    }

    #[test]
    fn normalized_placed_srvs_share_record_key_requiring_remake() {
        let mut resource = [0u32; 14];
        resource[0] = 3; // TEXTURE2D
        resource[4] = 512;
        resource[6] = 512;
        resource[8] = 71; // BC1_UNORM
        let mut d1 = [0u32; 16];
        d1[0] = 71;
        d1[1] = 4; // SRV TEXTURE2D
        d1[2] = 0x1688;
        d1[4] = 0;
        d1[5] = 10;
        d1[10] = 0x2000_0000;
        d1[11] = 0x0000_0001;

        let mut d2 = d1;
        d2[3] = 0xDEAD_BEEF;
        d2[8] = 0x1234_5678;
        d2[12..16].fill(0xCAFE_BABE);

        let w1 = words_for(View::Placed(false, resource, d1));
        let w2 = words_for(View::Placed(false, resource, d2));
        assert_eq!(
            w1, w2,
            "normalized placed SRVs at the same address produce identical record keys"
        );
    }

    #[test]
    fn decode_record_matches_constant_staged_and_untagged() {
        assert_eq!(decode_record([0; 8]), DecodedRecord::None);

        let cbv_words = constant_words(0x1_2345_6700, 512).expect("aligned CBV fits inline");
        assert_eq!(
            decode_record([VIEW_TAG, cbv_words[0], cbv_words[1], 0, 0, 0, 0, 0]),
            DecodedRecord::Constant(0x1_2345_6700, 512)
        );

        let staged = decode_record([VIEW_TAG, 42, 7, 1, 2, 3, 4, 5]);
        assert_eq!(
            staged,
            DecodedRecord::Staged(Record { i: 42, generation: 7, carried: [1, 2, 3, 4, 5] })
        );
    }

    #[test]
    fn view_generation_mirror_tracks_create_forget_and_reuse() {
        let fake_res: usize = 0x7000_BEEF_1234;
        let view = View::Shader(fake_res, None);
        let [i, gen1] = words_for(view.clone());
        assert_eq!(gen1 >> KIND_SHIFT, 0);
        assert!(view_generation_alive(i, gen1));
        assert!(!view_generation_alive(i, gen1.wrapping_add(1)));

        forget(fake_res);
        assert!(!view_generation_alive(i, gen1));

        // Recreate on another fake resource; generation must be live for new words.
        let fake_res2: usize = 0x7000_BEEF_5678;
        let [i2, gen2] = words_for(View::Shader(fake_res2, None));
        assert!(view_generation_alive(i2, gen2));
        assert!(!view_generation_alive(i, gen1));
        forget(fake_res2);
        assert!(!view_generation_alive(i2, gen2));
    }

    /// The title's last release of a buffer while a thread of ours reads a
    /// view of it: the buffer and its views stay until that is over.
    #[test]
    fn a_view_held_outlives_the_titles_last_release_of_its_object() {
        let buffer = crate::resource::test_buffer(4096);
        let view = View::Shader(buffer as usize, None);
        let [i, generation] = words_for(view.clone());
        let left = std::rc::Rc::new(std::cell::Cell::new(None));
        let told = left.clone();
        VIEW_FOUND.set(Some(Box::new(move || told.set(Some(crate::resource::test_release(buffer))))));
        let (found, pin) = view_held(i, generation).expect("a live view");
        assert_eq!(left.get(), Some(1), "the pin has the last reference");
        assert!(found == view && found.is_buffer());
        assert!(view_generation_alive(i, generation));
        drop(pin);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while view_generation_alive(i, generation) && std::time::Instant::now() < until {
            std::thread::yield_now();
        }
        assert!(!view_generation_alive(i, generation), "it ends");
        assert!(view_held(i, generation).is_none());
        // A view of no object has nothing to keep.
        let [i, generation] = words_for(View::Shader(0, None));
        assert!(view_held(i, generation).is_some_and(|(_, pin)| pin.is_none()));
    }

    #[test]
    fn shape_number_fast_matches_shape_number() {
        let mut resource = [0u32; 14];
        resource[0] = 1; // BUFFER
        resource[4] = 8192;
        let mut desc = [0u32; 16];
        desc[0] = 39; // R32_TYPELESS
        desc[1] = 1; // BUFFER
        desc[2] = 5768;
        desc[6] = 2048;
        desc[8] = 1; // RAW
        let (shape, _) = shape_of(false, &resource, &desc);
        let n_old = shape_number(shape).expect("shape_number");
        let (n_fast1, layout1, _) = lookup_placed_srv_fast(&shape, 0x1234_0000).expect("lookup miss->fill");
        let (n_fast2, layout2, _) = lookup_placed_srv_fast(&shape, 0x1234_0000).expect("lookup hit");
        assert_eq!(n_old, n_fast1);
        assert_eq!(n_old, n_fast2);
        assert_eq!(layout1, Some((0, 8192, 8192)));
        assert_eq!(layout1, layout2);
    }

    #[test]
    fn hot3a_placed_srv_fast_norm_matches_legacy_and_microbench() {
        use std::hint::black_box;
        use std::time::Instant;

        // Verify `normalize_placed_srv_view_fast` matches `normalize_placed_view_desc` across all dimensions.
        for dim in 0u32..=12 {
            let mut desc = [0xDEAD_BEEFu32; 16];
            desc[0] = 39;
            desc[1] = dim;
            desc[2] = 5768;
            desc[4] = 16;
            desc[5] = 0;
            desc[6] = 2048;
            desc[7] = 0;
            desc[8] = 1;
            assert_eq!(
                normalize_placed_srv_view_fast(&desc),
                normalize_placed_view_desc(false, &desc),
                "dimension {dim} mismatch"
            );
        }

        // Verify `lookup_placed_srv_fast_parts` matches `lookup_placed_srv_fast`.
        let mut raw_res = [0u32; 14];
        raw_res[0] = 1; // BUFFER
        raw_res[1] = 0x1234; // dirty padding
        raw_res[4] = 16384;
        raw_res[13] = 0x5678; // dirty padding
        let mut raw_desc = [0xAAAA_BBBBu32; 16];
        raw_desc[0] = 39;
        raw_desc[1] = 1;
        raw_desc[2] = 5768;
        raw_desc[4] = 0;
        raw_desc[5] = 0;
        raw_desc[6] = 4096;
        raw_desc[7] = 0;
        raw_desc[8] = 1;

        let old_res = crate::resource::placed_desc_key(&raw_res);
        let old_view = normalize_placed_view_desc(false, &raw_desc);
        let old_shape: Shape = (false, old_res, old_view);
        let ans_old = lookup_placed_srv_fast(&old_shape, 0x1234_0000);

        let mut new_res = raw_res;
        new_res[1] = 0;
        new_res[13] = 0;
        let new_view = normalize_placed_srv_view_fast(&raw_desc);
        let ans_new = lookup_placed_srv_fast_parts(&new_res, &new_view, 0x1234_0000);
        assert_eq!(ans_old, ans_new);

        let iters = 300_000usize;
        let t_old = Instant::now();
        let mut acc_old = 0u64;
        for _ in 0..iters {
            let rr = black_box(raw_res);
            let rd = black_box(raw_desc);
            let rk = crate::resource::placed_desc_key(&rr);
            let nv = normalize_placed_view_desc(false, &rd);
            let sh: Shape = (false, rk, nv);
            if let Some((n, _, _)) = lookup_placed_srv_fast(&sh, black_box(0x1234_0000)) {
                acc_old = acc_old.wrapping_add(u64::from(n));
            }
        }
        let dt_old = t_old.elapsed();

        let t_new = Instant::now();
        let mut acc_new = 0u64;
        for _ in 0..iters {
            let mut rr = black_box(raw_res);
            let rd = black_box(raw_desc);
            rr[1] = 0;
            rr[13] = 0;
            let nv = normalize_placed_srv_view_fast(&rd);
            if let Some((n, _, _)) = lookup_placed_srv_fast_parts(&rr, &nv, black_box(0x1234_0000)) {
                acc_new = acc_new.wrapping_add(u64::from(n));
            }
        }
        let dt_new = t_new.elapsed();
        assert_eq!(acc_old, acc_new);
        eprintln!(
            "BENCH_HOT3A placed_srv_fast_norm ({iters} calls): old={:.2} ns/call new={:.2} ns/call speedup={:.1}x",
            dt_old.as_nanos() as f64 / iters as f64,
            dt_new.as_nanos() as f64 / iters as f64,
            dt_old.as_secs_f64() / dt_new.as_secs_f64().max(1e-9),
        );
    }

    /// Views written in and beside a persistent table: only those in it count,
    /// once `counts` was called (`first`: a write before that, which does not).
    fn views_written_in_a_table(first: bool, counts: fn()) {
        #[repr(align(32))]
        struct Slots([[u32; 8]; 4]);
        let mut slots = Box::new(Slots([[0; 8]; 4]));
        let base = std::ptr::from_mut(&mut *slots) as u64;
        let at = |k: u64| base + 32 * k;
        // Slots 1 and 2 are the table.
        let table = at(1);
        let outside = [at(0), at(3)];
        crate::tablefill::set_persistent_for_test(table, 2);
        let before = crate::tablefill::writes(0);
        if first {
            super::write_words(table + 32, 1, 1, Some([0; 5]));
            assert_eq!(crate::tablefill::writes(0), before);
        }
        counts();
        super::write_words(table + 32, 1, 1, Some([0; 5]));
        assert_eq!(crate::tablefill::writes(0), before + 1);
        for handle in outside {
            super::write_words(handle, 1, 1, Some([0; 5]));
        }
        assert_eq!(crate::tablefill::writes(0), before + 1);
        assert_eq!(slots.0.map(|slot| slot[0]), [VIEW_TAG, 0, VIEW_TAG, VIEW_TAG]);
    }

    #[test]
    fn a_view_made_in_a_persistent_table_counts_as_a_write_of_it() {
        let name = "a_view_made_in_a_persistent_table_counts_as_a_write_of_it";
        crate::host::alone_in_process::alone(module_path!(), name, &[("XIAOHU_RECORDER_FAST", "1")], || {
            views_written_in_a_table(false, || ());
        });
    }

    #[test]
    fn the_check_of_the_deferred_lists_counts_a_view_made_in_a_persistent_table() {
        let name = "the_check_of_the_deferred_lists_counts_a_view_made_in_a_persistent_table";
        let switches = [("XIAOHU_RECORDER_FAST", "0"), ("XIAOHU_THIN_CHECK", "1")];
        crate::host::alone_in_process::alone(module_path!(), name, &switches, || {
            views_written_in_a_table(true, || assert!(crate::list::thin_check::start()));
        });
    }

    #[test]
    fn cpud_placed_cache_2way_and_stripe_page_checks_and_benches() {
        use std::hint::black_box;
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::time::Instant;

        // 1. Equivalence of 2-way UnsafeCell cache across 96 distinct buffer shapes (forces
        //    conflict misses in 64-slot direct-mapped cache, zero conflicts in 128x2 2-way).
        let mut shapes_res = Vec::with_capacity(96);
        let mut shapes_view = Vec::with_capacity(96);
        for k in 0u32..96 {
            let mut r = [0u32; 14];
            r[0] = 1;
            r[4] = (k + 1) * 256;
            r[6] = 1;
            r[7] = 1 | (1 << 16);
            r[9] = 1;
            r[11] = 1;
            let mut d = [0u32; 16];
            d[0] = 39; // R32_TYPELESS
            d[1] = 1;  // BUFFER
            d[2] = 5768;
            d[6] = (k + 1) * 64;
            d[8] = 1;  // RAW
            let v = normalize_placed_srv_view_fast(&d);
            shapes_res.push(r);
            shapes_view.push(v);
        }
        for k in 0..96 {
            let old = lookup_placed_srv_fast_parts(&shapes_res[k], &shapes_view[k], 0x1234_0000);
            let new = lookup_placed_srv_fast_2way(&shapes_res[k], &shapes_view[k], 0x1234_0000);
            assert_eq!(old, new, "shape {k} mismatch");
        }
        // Check `in_shader_heap_fast_cell` matches `in_shader_heap_fast`.
        for h in [0u64, 0x1000, 0x1234_0000, u64::MAX - 32] {
            assert_eq!(in_shader_heap_fast_cell(h), in_shader_heap_fast(h));
        }

        // 2. Equivalence of aligned `write_words` + `read_record::<8>`.
        #[repr(align(32))]
        struct AlignedSlot([u32; 8]);
        let mut slot = AlignedSlot([0; 8]);
        let handle = (&raw mut slot.0) as u64;
        let carried = [11, 22, 33, 44, 55];
        write_words(handle, 0xABCD, 0x1234_5678, Some(carried));
        assert_eq!(
            read_record::<8>(handle),
            [VIEW_TAG, 0xABCD, 0x1234_5678, 11, 22, 33, 44, 55]
        );

        // 3. Microbench: 96-shape working set lookup (direct-mapped 64 vs 2-way 256 UnsafeCell).
        let rounds = 3_000usize;
        let total_calls = rounds * 96;
        let t_old = Instant::now();
        let mut acc_old = 0u64;
        for _ in 0..rounds {
            for k in 0..96 {
                if let Some((n, _, _)) = lookup_placed_srv_fast_parts(
                    black_box(&shapes_res[k]),
                    black_box(&shapes_view[k]),
                    black_box(0x1234_0000),
                ) {
                    acc_old = acc_old.wrapping_add(u64::from(n));
                }
            }
        }
        let dt_old = t_old.elapsed();

        let t_new = Instant::now();
        let mut acc_new = 0u64;
        for _ in 0..rounds {
            for k in 0..96 {
                if let Some((n, _, _)) = lookup_placed_srv_fast_2way(
                    black_box(&shapes_res[k]),
                    black_box(&shapes_view[k]),
                    black_box(0x1234_0000),
                ) {
                    acc_new = acc_new.wrapping_add(u64::from(n));
                }
            }
        }
        let dt_new = t_new.elapsed();
        assert_eq!(acc_old, acc_new);
        eprintln!(
            "BENCH_CPUD placed_srv_2way_96shapes ({total_calls} calls): old={:.2} ns/call new={:.2} ns/call speedup={:.2}x",
            dt_old.as_nanos() as f64 / total_calls as f64,
            dt_new.as_nanos() as f64 / total_calls as f64,
            dt_old.as_secs_f64() / dt_new.as_secs_f64().max(1e-9),
        );

        // 4. Microbench: `in_shader_heap` (`RefCell`+loop vs `UnsafeCell`+bbox).
        let sh_iters = 500_000usize;
        let t_sh_old = Instant::now();
        let mut sh_old = 0usize;
        for i in 0..sh_iters {
            sh_old += usize::from(in_shader_heap_fast(black_box(0x1234_0000 + (i as u64) * 32)));
        }
        let dt_sh_old = t_sh_old.elapsed();
        let t_sh_new = Instant::now();
        let mut sh_new = 0usize;
        for i in 0..sh_iters {
            sh_new += usize::from(in_shader_heap_fast_cell(black_box(0x1234_0000 + (i as u64) * 32)));
        }
        let dt_sh_new = t_sh_new.elapsed();
        assert_eq!(sh_old, sh_new);
        eprintln!(
            "BENCH_CPUD in_shader_heap_fast ({sh_iters} calls): old={:.2} ns/call new={:.2} ns/call speedup={:.2}x",
            dt_sh_old.as_nanos() as f64 / sh_iters as f64,
            dt_sh_new.as_nanos() as f64 / sh_iters as f64,
            dt_sh_old.as_secs_f64() / dt_sh_new.as_secs_f64().max(1e-9),
        );

        // 5. Microbench: 4-thread sequential descriptor writes (`(h>>5)&63` vs `(h>>10)&255` stripes).
        let bench_stripes: Vec<Stripe> = (0..STRIPES_BLOCK).map(|_| Stripe(AtomicU64::new(0))).collect();
        let threads = 4usize;
        let per_thread = 100_000usize;
        let run_mt = |block_hash: bool| -> std::time::Duration {
            let start = Instant::now();
            std::thread::scope(|s| {
                for t in 0..threads {
                    let stripes = &bench_stripes;
                    s.spawn(move || {
                        // Each thread writes sequential 32-byte slots in its own 16 MiB heap slice.
                        let base = 0x1000_0000u64 + (t as u64) * 0x0100_0000;
                        for k in 0..per_thread {
                            let h = base + (k as u64) * 32;
                            let idx = if block_hash {
                                (h >> 10) as usize & (STRIPES_BLOCK - 1)
                            } else {
                                (h >> 5) as usize & (STRIPES_LEGACY - 1)
                            };
                            let st = &stripes[idx].0;
                            st.fetch_add(1, Ordering::Relaxed);
                            std::sync::atomic::fence(Ordering::Release);
                            black_box(h);
                            st.fetch_add(STRIPE_DONE - 1, Ordering::Release);
                        }
                    });
                }
            });
            start.elapsed()
        };
        let dt_st_old = run_mt(false);
        let dt_st_new = run_mt(true);
        let st_total = threads * per_thread;
        eprintln!(
            "BENCH_CPUD stripe_4t_seq_writes ({st_total} ops): old_slot64={:.2} ns/op new_block256={:.2} ns/op speedup={:.2}x",
            dt_st_old.as_nanos() as f64 / st_total as f64,
            dt_st_new.as_nanos() as f64 / st_total as f64,
            dt_st_old.as_secs_f64() / dt_st_new.as_secs_f64().max(1e-9),
        );
    }

    #[test]
    fn read_slot_matches_staged_record_view_and_raw_bytes_across_record_kinds() {
        use super::{
            Record, SlotKind, SlotRead, VIEW_TAG, constant_words, read_slot, record_view, staged_record, view,
            write_record, write_words,
        };

        // Null handle produces zeroed raw words and SlotKind::Other.
        assert_eq!(read_slot(0), SlotRead { raw: [0; 4], kind: SlotKind::Other });
        assert_eq!(view(0), None);

        #[repr(align(32))]
        struct AlignedSlot([u32; 8]);
        let mut slot = AlignedSlot([0xDEAD_BEEF, 1, 2, 3, 4, 5, 6, 7]);
        let handle = (&raw mut slot.0) as u64;

        // 1. Non-VIEW_TAG / freed slot -> Other, matching staged_record == None and view == None.
        // SAFETY: `slot` is an aligned 32-byte local owned by this test.
        let expected_raw = unsafe { (handle as *const [u64; 4]).read_unaligned() };
        let got = read_slot(handle);
        assert_eq!(got.raw, expected_raw);
        assert_eq!(got.kind, SlotKind::Other);
        assert_eq!(staged_record(handle), None);
        assert_eq!(view(handle), None);

        // 2. Inline Constant (< 16 KiB exact size) -> Constant(addr, size).
        let small_addr = 0x0000_1234_5678_9AB0u64;
        let small_size = 512u32;
        assert!(write_record(handle, View::Constant(small_addr, small_size)));
        // SAFETY: as above.
        let expected_raw = unsafe { (handle as *const [u64; 4]).read_unaligned() };
        let got = read_slot(handle);
        assert_eq!(got.raw, expected_raw);
        assert_eq!(got.kind, SlotKind::Constant(small_addr, small_size));
        assert_eq!(staged_record(handle), None);
        assert_eq!(view(handle), Some(View::Constant(small_addr, small_size)));

        // 3. Inline Constant (>= 16 KiB, 256-byte multiple) -> Constant(addr, size).
        let large_addr = 0x0000_00AB_CDEF_0100u64;
        let large_size = 65_536u32;
        assert!(constant_words(large_addr, large_size).is_some());
        assert!(write_record(handle, View::Constant(large_addr, large_size)));
        // SAFETY: as above.
        let expected_raw = unsafe { (handle as *const [u64; 4]).read_unaligned() };
        let got = read_slot(handle);
        assert_eq!(got.raw, expected_raw);
        assert_eq!(got.kind, SlotKind::Constant(large_addr, large_size));
        assert_eq!(staged_record(handle), None);
        assert_eq!(view(handle), Some(View::Constant(large_addr, large_size)));

        // 4. Staged record with non-zero carried payload -> Staged(Record) matching staged_record.
        let carried = [0x1111_2222, 0x3333_4444, 0x5555_6666, 0x7777_8888, 0x9999_AAAA];
        write_words(handle, 42, 7, Some(carried));
        // SAFETY: as above.
        let expected_raw = unsafe { (handle as *const [u64; 4]).read_unaligned() };
        let expected_rec = Record { i: 42, generation: 7, carried };
        let got = read_slot(handle);
        assert_eq!(got.raw, expected_raw);
        assert_eq!(got.kind, SlotKind::Staged(expected_rec));
        assert_eq!(staged_record(handle), Some(expected_rec));
        assert_eq!(got.raw[0] as u32, VIEW_TAG);

        // 5. Fallback table-entry Constant (size >= 16 KiB, not multiple of 256) -> Staged(r)
        // whose `record_view(r)` resolves to the exact same `View::Constant` as `view(handle)`.
        let odd_addr = 0x0000_0010_2030_4000u64;
        let odd_size = 16_385u32;
        assert!(constant_words(odd_addr, odd_size).is_none());
        assert!(write_record(handle, View::Constant(odd_addr, odd_size)));
        // SAFETY: as above.
        let expected_raw = unsafe { (handle as *const [u64; 4]).read_unaligned() };
        let got = read_slot(handle);
        assert_eq!(got.raw, expected_raw);
        let SlotKind::Staged(rec) = got.kind else {
            panic!("expected fallback table-entry constant to decode as SlotKind::Staged, got {:?}", got.kind);
        };
        assert_eq!(staged_record(handle), Some(rec));
        assert_eq!(record_view(rec), Some(View::Constant(odd_addr, odd_size)));
        assert_eq!(record_view(rec), view(handle));
    }

    #[test]
    fn read_slot_retries_torn_stripe_writes_and_observes_only_complete_records() {
        use super::read_tests::read_across_writes;
        use super::{Record, SlotKind, VIEW_TAG, constant_words, decode_slot, read_slot};

        let [const_i, const_gen] = constant_words(0x1_0000_4000, 1024).expect("inline constant fits");
        let rec_a = [VIEW_TAG, const_i, const_gen, 0, 0, 0, 0, 0];
        let rec_b = [VIEW_TAG, 99, 5, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE];
        let expected_a = decode_slot(rec_a);
        let expected_b = decode_slot(rec_b);
        assert_eq!(expected_a.kind, SlotKind::Constant(0x1_0000_4000, 1024));
        assert_eq!(
            expected_b.kind,
            SlotKind::Staged(Record { i: 99, generation: 5, carried: [0xAA, 0xBB, 0xCC, 0xDD, 0xEE] })
        );

        // A reader blocked on the partial staged record sees the entire published slot.
        assert_eq!(read_across_writes(rec_b, &[], read_slot), expected_b);

        // Change kind between copying and validation in both directions. The retry
        // must return the new raw words and their matching decoded kind.
        assert_eq!(read_across_writes(rec_a, &[rec_b, rec_a, rec_b], read_slot), expected_b);
        assert_eq!(read_across_writes(rec_b, &[rec_a], read_slot), expected_a);
    }

    #[test]
    fn host_heap_failure_retries_once_then_backs_off_and_deduplicates_pending() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::{Duration, Instant};

        let heap = super::test_view_heap();
        {
            let mut p = heap.pending.lock().unwrap();
            p.queue(4);
            p.queue(4);
            p.queue(7);
        }
        let t0 = Instant::now();
        let attempts = AtomicUsize::new(0);

        // First failure deduplicates pending and arms an immediate second try.
        assert!(heap.host_with(|| t0, |_, _| {
            attempts.fetch_add(1, Ordering::Relaxed);
            None
        }).is_none());
        assert_eq!(attempts.load(Ordering::Relaxed), 1);
        {
            let mut p = heap.pending.lock().unwrap();
            assert_eq!(p.slots, vec![4, 7]);
            p.queue(4);
            p.queue(9);
            p.queue(7);
            assert_eq!(p.slots, vec![4, 7, 9]);
        }

        // Immediate retry runs, fails again, and enforces a 1s cooldown.
        assert!(heap.host_with(|| t0, |_, _| {
            attempts.fetch_add(1, Ordering::Relaxed);
            None
        }).is_none());
        assert_eq!(attempts.load(Ordering::Relaxed), 2);

        // During cooldown, creation is not attempted again.
        assert!(heap.host_with(|| t0 + Duration::from_millis(500), |_, _| {
            attempts.fetch_add(1, Ordering::Relaxed);
            None
        }).is_none());
        assert_eq!(attempts.load(Ordering::Relaxed), 2);

        // Once cooldown expires, creation is attempted again.
        assert!(heap.host_with(|| t0 + Duration::from_secs(1), |_, _| {
            attempts.fetch_add(1, Ordering::Relaxed);
            None
        }).is_none());
        assert_eq!(attempts.load(Ordering::Relaxed), 3);
    }

    /// Runs `body` in a process of its own, with what makes a view heap with
    /// its host heap, drops it and tells whether the host heap is still there.
    fn with_dropped_heaps(name: &str, body: impl FnOnce(fn() -> std::sync::Weak<super::host::HostHeap>)) {
        crate::host::alone_in_process::alone(module_path!(), name, &[], || {
            if crate::host::host().is_none() {
                eprintln!("skipped: no host GPU here");
                return;
            }
            body(|| {
                let heap = super::registered_test_view_heap();
                assert!(heap.host().is_some(), "a host view heap");
                let host = heap.host.get().map(std::sync::Arc::downgrade);
                drop(heap);
                host.expect("made above")
            });
        });
    }

    /// The card may read what a view heap's slots show while a submission
    /// runs, whether the title dropped the heap or not.
    #[test]
    fn a_dropped_view_heap_stays_until_the_submissions_running_have_finished() {
        use crate::host::{started, test_finish_submission, test_mark_submission_started};
        let name = "a_dropped_view_heap_stays_until_the_submissions_running_have_finished";
        with_dropped_heaps(name, |dropped_heap| {
            let n = started() + 1;
            test_mark_submission_started(n);
            let host = dropped_heap();
            assert!(host.upgrade().is_some(), "gone while a submission runs");
            test_finish_submission(n);
            assert!(host.upgrade().is_none(), "kept after the submission");
            // With nothing running it goes with the title's heap.
            assert!(dropped_heap().upgrade().is_none(), "kept with the card idle");
        });
    }
}
