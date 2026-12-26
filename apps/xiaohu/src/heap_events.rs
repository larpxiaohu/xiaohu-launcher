//! The title's statements that a range of its graphics heap is written,
//! heard for the heap as a card buffer (`xiaohu_gpu::heapfeed`):
//! each detour turns its function's
//! arguments into byte ranges of title memory and tells the feed. The table
//! for the build is `xiaohu_game::hooks::HeapEvents`. What the feed does
//! with a range is its own.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering, fence};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};

use xiaohu_game::hooks::{Function, HeapEvents, RecordPool, ViewItems};
use xiaohu_hle::heapfeed::{self, Event};

/// `XIAOHU_HEAP_EVENTS_FAST` (or `VICTORY_HEAP_EVENTS_FAST`, default ON):
/// avoid global `BTreeMap` heap nodes in `LAST_KEPT`, precompute frame-heap
/// writeback base addresses, use lock-free atomic heap marks, and hoist pool
/// lookup + 64-bit bloom pre-filter in `enqueue_pages`. Pure waste removal.
#[inline]
fn heap_events_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let val = std::env::var("XIAOHU_HEAP_EVENTS_FAST")
            .or_else(|_| std::env::var("VICTORY_HEAP_EVENTS_FAST"))
            .ok();
        !matches!(
            val.as_deref().map(str::trim),
            Some("0" | "false" | "off" | "no" | "FALSE" | "OFF" | "NO")
        )
    })
}

/// Precomputed addresses of the `frame_heaps.written_back` base globals
/// (`image + f.base + 8 * heap`) populated once in [`heap_events`].
static WRITEBACK_BASE_ADDRS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
static WRITEBACK_BASE_COUNT: AtomicUsize = AtomicUsize::new(0);

/// `XIAOHU_DRAWPACKET_BATCH` (or `VICTORY_DRAWPACKET_BATCH`, default OFF):
/// buffer small `written_back` announcements (<= 4 KiB) made inside
/// `drawpacket_built` on the same worker thread and submit them together with
/// the final 92-byte draw record in one `heapfeed::written_batch` call.
fn drawpacket_batch_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let is_one = |k: &str| std::env::var_os(k).is_some_and(|v| v == "1");
        is_one("XIAOHU_DRAWPACKET_BATCH") || is_one("VICTORY_DRAWPACKET_BATCH")
    })
}

const DP_BATCH_CAP: usize = 16;
const DP_BATCH_MAX_LEN: usize = 4096;

struct DrawPacketBatch {
    depth: u32,
    len: usize,
    entries: [(usize, usize); DP_BATCH_CAP],
}

impl DrawPacketBatch {
    const fn new() -> Self {
        Self { depth: 0, len: 0, entries: [(0, 0); DP_BATCH_CAP] }
    }
}

thread_local! {
    static DP_BATCH: RefCell<DrawPacketBatch> = const { RefCell::new(DrawPacketBatch::new()) };
}

/// If this thread is inside `drawpacket_built` (`XIAOHU_DRAWPACKET_BATCH=1`),
/// buffers `(address, len)` and returns `true`; otherwise returns `false`.
#[inline]
fn dp_batch_push(address: usize, len: usize) -> bool {
    let mut overflow: Option<([(usize, usize); DP_BATCH_CAP], usize)> = None;
    let buffered = DP_BATCH.with(|cell| {
        let mut b = cell.borrow_mut();
        if b.depth == 0 {
            return false;
        }
        if b.len == DP_BATCH_CAP {
            overflow = Some((b.entries, b.len));
            b.len = 0;
        }
        let idx = b.len;
        b.entries[idx] = (address, len);
        b.len = idx + 1;
        true
    });
    if let Some((entries, n)) = overflow {
        heapfeed::written_batch(&entries[..n], Event::WriteBack);
    }
    buffered
}

struct DrawPacketGuard(bool);

impl DrawPacketGuard {
    #[inline]
    fn enter() -> Self {
        if !drawpacket_batch_on() {
            return Self(false);
        }
        DP_BATCH.with(|cell| {
            cell.borrow_mut().depth += 1;
        });
        Self(true)
    }

    #[inline]
    fn push_and_finish(self, record: usize, len: usize) {
        if self.0 && record != 0 && len > 0 {
            let _ = dp_batch_push(record, len);
        }
        drop(self);
    }
}

impl Drop for DrawPacketGuard {
    fn drop(&mut self) {
        if !self.0 {
            return;
        }
        let flushed = DP_BATCH.with(|cell| {
            let mut b = cell.borrow_mut();
            b.depth = b.depth.saturating_sub(1);
            if b.depth == 0 && b.len > 0 {
                let n = b.len;
                b.len = 0;
                Some((b.entries, n))
            } else {
                None
            }
        });
        if let Some((entries, n)) = flushed {
            heapfeed::written_batch(&entries[..n], Event::WriteBack);
        }
    }
}

/// Ranges told to the feed. A test hears them as well ([`told`]).
#[inline]
fn tell(ranges: &[(usize, usize)], event: Event) {
    #[cfg(test)]
    told::hear(ranges, event);
    match *ranges {
        [(address, len)] => heapfeed::written(address, len, event),
        _ => heapfeed::written_batch(ranges, event),
    }
}

/// What this thread told the feed, with the bytes as they were then.
#[cfg(test)]
mod told {
    use super::{Event, RefCell};

    pub(super) type Heard = Vec<(Event, usize, Vec<u8>)>;

    thread_local! {
        static HEARD: RefCell<Option<Heard>> = const { RefCell::new(None) };
    }

    pub(super) fn hear(ranges: &[(usize, usize)], event: Event) {
        HEARD.with(|heard| {
            if let Some(heard) = heard.borrow_mut().as_mut() {
                for &(address, len) in ranges {
                    // SAFETY: only a test that listens gets here, and it
                    // tells ranges of its own pool.
                    let bytes = unsafe { std::slice::from_raw_parts(address as *const u8, len) }.to_vec();
                    heard.push((event, address, bytes));
                }
            }
        });
    }

    pub(super) fn listen(f: impl FnOnce()) -> Heard {
        HEARD.with(|heard| *heard.borrow_mut() = Some(Vec::new()));
        f();
        HEARD.with(|heard| heard.borrow_mut().take()).unwrap_or_default()
    }
}

/// Fixed-capacity stack accumulator that flushes to `heapfeed::written_batch`
/// without heap allocations.
struct StackBatch<const N: usize> {
    buf: [(usize, usize); N],
    len: usize,
    event: Event,
}

impl<const N: usize> StackBatch<N> {
    #[inline]
    const fn new(event: Event) -> Self {
        Self { buf: [(0, 0); N], len: 0, event }
    }

    #[inline]
    fn push(&mut self, address: usize, len: usize) {
        if len == 0 {
            return;
        }
        if self.len == N {
            self.flush();
        }
        self.buf[self.len] = (address, len);
        self.len += 1;
    }

    #[inline]
    fn flush(&mut self) {
        if self.len > 0 {
            let n = self.len;
            self.len = 0;
            tell(&self.buf[..n], self.event);
        }
    }
}

/// The build's table and the image's base, set before the first detour is
/// placed.
static TABLE: OnceLock<(HeapEvents, usize)> = OnceLock::new();

/// The functions as they were, one per hook, by the indices below.
static ORIGINALS: [AtomicUsize; 18] = [const { AtomicUsize::new(0) }; 18];
const WRITEBACK: usize = 0;
const FLIP: usize = 1;
const ENQUEUE_LISTS: usize = 2;
const ENQUEUE_BATCH: usize = 3;
const KICK: usize = 4;
const KICK_ASYNC: usize = 5;
const END_PHASE_SUBMIT: usize = 6;
const MATERIAL_CREATE: usize = 7;
const MATERIAL_SET_PARAM: usize = 8;
const MATERIAL_SET_TEXTURE: usize = 9;
const MATERIAL_REBUILD_TEXTURES: usize = 10;
const MATERIAL_BIND: usize = 11;
const RECORD_REBUILD: usize = 12;
const DRAWPACKET_BUILD: usize = 13;
const DISCARD_BATCH: usize = 14;
const VIEW_FINISH: usize = 15;
const MATERIAL_COPY_PARAM: usize = 16;
#[cfg(feature = "diagnostics")]
const HIT_RECORD: usize = 17;

/// # Safety
/// Slot `row` of [`ORIGINALS`] holds the function as it was, of type `F`
/// (stored by the detour before the hook could be reached).
unsafe fn original<F: Copy>(row: usize) -> F {
    let at = ORIGINALS[row].load(Ordering::Acquire);
    // SAFETY: by the contract, a function pointer of type `F`.
    unsafe { std::mem::transmute_copy(&at) }
}

/// A field of a title structure.
///
/// # Safety
/// `address` is readable for a `T`.
unsafe fn load<T: Copy>(address: usize) -> T {
    // SAFETY: by the contract.
    unsafe { (address as *const T).read_unaligned() }
}

/// A title global, which other threads may store meanwhile (a single
/// aligned load).
///
/// # Safety
/// `address` is a global of the title's image, aligned for a `T`.
unsafe fn global<T: Copy>(address: usize) -> T {
    // SAFETY: by the contract.
    unsafe { (address as *const T).read_volatile() }
}

/// What the detours saw that the reading of the title's code says does not
/// happen, since the start, by the indices below: a walk of a page chain longer than the
/// pool has pages (stopped there); a page or a kept cursor outside the
/// transient pool or its page (not marked); a page's mark below its
/// cursor, so of an earlier lifetime of the page (ignored); the bytes by
/// which a context's cursor at the nested enqueue of a kick and of an end
/// of phase stood below its cursor at the outer entry less the trim; the
/// transient bytes allocated inside an async kick. And how often a
/// material's bind ended while a setter of material instances ran on
/// another thread, and of those how often the setter was of the bound
/// material, so that the bind waited for it ([`setters_done`]).
static SEEN: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
const WALK_STOPPED: usize = 0;
const OUTSIDE: usize = 1;
const STALE_MARK: usize = 2;
const KICK_BELOW_TRIM: usize = 3;
const END_PHASE_BELOW_TRIM: usize = 4;
const ASYNC_KICK_ALLOCATED: usize = 5;
const BIND_WHILE_SETTING: usize = 6;
const BIND_WAITED: usize = 7;

fn seen(what: usize, n: u64) {
    SEEN[what].fetch_add(n, Ordering::Relaxed);
}

/// `XIAOHU_COMPUTE_PAGES` (or `VICTORY_COMPUTE_PAGES`, default ON): the
/// pages an async compute context has left and still holds go up with the
/// batch that reads them ([`compute_enqueued`], [`compute_kicked`]). `0`:
/// only its freed pages and its kept page do, as before; the pages left out
/// are counted all the same.
fn compute_pages() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_core::switch::asked_either("XIAOHU_COMPUTE_PAGES", "VICTORY_COMPUTE_PAGES").unwrap_or(true);
        if !on {
            tracing::warn!(
                "heap events: constants in pages an async compute context has left and still holds do not go up with \
                 its batches: the card reads the bytes before them (XIAOHU_COMPUTE_PAGES=0)"
            );
        }
        on
    })
}

/// `XIAOHU_TEST_STALE_PAGES` (test only, unset: none): this word goes over
/// the card's copy of each page [`compute_pages`] is about, in the place
/// where its bytes are due, as if the page's earlier life had left it there.
/// With the switch on the title's bytes follow it at once.
fn test_stale_pages() -> Option<u32> {
    static WORD: OnceLock<Option<u32>> = OnceLock::new();
    *WORD.get_or_init(|| {
        let word = parse_stale(std::env::var("XIAOHU_TEST_STALE_PAGES").ok().as_deref())?;
        tracing::warn!(
            "test: {word:#x} is written over the pages async compute contexts left, before their bytes \
             (XIAOHU_TEST_STALE_PAGES)"
        );
        Some(word)
    })
}

/// `1`: a small number (as a count it is too many but ends, as a real number
/// it is nothing); a hexadecimal number after `0x`: that word.
fn parse_stale(raw: Option<&str>) -> Option<u32> {
    match raw?.trim() {
        "1" => Some(0x400),
        word => u32::from_str_radix(word.strip_prefix("0x")?, 16).ok(),
    }
}

/// What is done with a compute context's retired pages.
#[derive(Clone, Copy)]
struct ComputeWay {
    /// [`compute_pages`].
    send: bool,
    /// [`test_stale_pages`].
    stale: Option<u32>,
}

fn compute_way() -> ComputeWay {
    ComputeWay { send: compute_pages(), stale: test_stale_pages() }
}

/// Since the start, by the indices below: the async compute contexts' kicks
/// and the compute queues' batches; the pages (and their bytes) such a
/// context had taken since its kick before, left and still held at the
/// batch's enqueue, and those it had kept at its kick before and left since:
/// what goes up with the batch only by [`compute_pages`].
static COMPUTE: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
const ASYNC_KICKS: usize = 0;
const ASYNC_BATCHES: usize = 1;
const TAKEN_PAGES: usize = 2;
const KEPT_PAGES: usize = 4;

/// The pages a batch's context has left and still holds, on their way to the
/// feed: `compute` for an async compute context's, which are counted.
struct Retired {
    out: StackBatch<32>,
    compute: Option<ComputeWay>,
}

impl Retired {
    fn new(compute: Option<ComputeWay>) -> Self {
        Retired { out: StackBatch::new(Event::TransientRetired), compute }
    }

    /// The `len` bytes at `memory`; `kind`: [`TAKEN_PAGES`] or
    /// [`KEPT_PAGES`].
    fn push(&mut self, memory: usize, len: usize, kind: usize) {
        if let Some(way) = self.compute {
            COMPUTE[kind].fetch_add(1, Ordering::Relaxed);
            COMPUTE[kind + 1].fetch_add(len as u64, Ordering::Relaxed);
            if let Some(word) = way.stale {
                heapfeed::test_stale_bytes(memory, len, word);
            }
            if !way.send {
                return;
            }
        }
        self.out.push(memory, len);
    }

    fn flush(&mut self) {
        self.out.flush();
    }
}

/// The flips between two lines of [`SEEN`].
const FLIPS_PER_LINE: u64 = 300;
static FLIPS: AtomicU64 = AtomicU64::new(0);

/// A walk's bound where the title gives none (the entries of a batch, and
/// the pages before the pool is known): a guard against a wrong offset on a
/// title thread, far above what a batch holds.
const WALK_GUARD: usize = 1 << 16;

/// The transient pool as `transient_pool_init` made it, and per page the
/// cursor its holder had at its last kick (0: none since its last release).
struct Pool {
    base: usize,
    page: usize,
    marks: Box<[AtomicUsize]>,
}

impl Pool {
    /// The mark of the page at `memory`, if it is a page of the pool.
    fn mark(&self, memory: usize) -> Option<&AtomicUsize> {
        let offset = memory.wrapping_sub(self.base);
        if offset % self.page != 0 {
            return None;
        }
        self.marks.get(offset / self.page)
    }
}

#[cfg(test)]
mod pool_tests {
    use super::{AtomicUsize, Ordering, Pool};

    #[test]
    fn record_writes_follow_the_live_extent_and_skip_the_empty_record() {
        let r = xiaohu_game::hooks::hooks(xiaohu_game::KNOWN_BUILDS[0].blake3).unwrap().heap_events.unwrap().record_pool;
        let address = |index, bytes| super::record_address(&r, index, 77, 0x1000, 48, bytes);
        assert_eq!(address(19_999, 960_000), Some(0x1000 + 959_952));
        assert_eq!(address(20_000, 960_000), None);
        assert_eq!(address(0x8000_0000 | 39_999, 1_920_000), Some(0x1000 + 1_919_952));
        assert_eq!(address(40_000, 1_920_000), None);
        assert_eq!(address(0x8000_0000 | 77, 1_920_000), None);
        assert_eq!(address(0x1_FFFF, 1_920_000), None);
        assert_eq!(super::record_address(&r, 1, 77, usize::MAX - 60, 48, 960_000), None);
    }

    #[test]
    fn mark_selects_only_aligned_pages_inside_the_pool() {
        let pool = Pool {
            base: 0x1000,
            page: 0x100,
            marks: Box::new([AtomicUsize::new(0), AtomicUsize::new(0)]),
        };

        pool.mark(0x1000).unwrap().store(0x1010, Ordering::Relaxed);
        pool.mark(0x1100).unwrap().store(0x1120, Ordering::Relaxed);
        assert_eq!(pool.marks[0].load(Ordering::Relaxed), 0x1010);
        assert_eq!(pool.marks[1].load(Ordering::Relaxed), 0x1120);

        for address in [0x0f00, 0x1001, 0x11ff, 0x1200] {
            assert!(pool.mark(address).is_none(), "{address:#x}");
        }
    }
}

/// The detours' own state: how far each frame heap's write-back job went
/// (per heap of `FrameHeapGlobals::written_back`, the base it wrote back
/// from and the end of its range; (0, 0) none since the last flip), and the
/// transient pages' marks. The job writes on its thread and the flip reads
/// on the update thread; a page's mark is set by its context's thread at a
/// kick and taken by the enqueuing or discarding thread at its release,
/// which follows the page's retirement. The enqueues and the discard are
/// the only releases of a page to the free list.
struct Marks {
    heaps: Mutex<[(usize, usize); 3]>,
    heaps_atomic: [[AtomicUsize; 2]; 3],
    pool: OnceLock<Pool>,
}

static MARKS: Marks = Marks {
    heaps: Mutex::new([(0, 0); 3]),
    heaps_atomic: [const { [const { AtomicUsize::new(0) }; 2] }; 3],
    pool: OnceLock::new(),
};

impl Marks {
    /// The write-back job wrote heap `i` back from its base to `end`.
    fn job_wrote(&self, i: usize, base: usize, end: usize) {
        if heap_events_fast() && i < 3 {
            // The flip runs on the update thread with the render thread idle,
            // so storing `end` before `base` (Release) gives exact visibility.
            self.heaps_atomic[i][1].store(end, Ordering::Relaxed);
            self.heaps_atomic[i][0].store(base, Ordering::Release);
            return;
        }
        self.heaps.lock().unwrap_or_else(PoisonError::into_inner)[i] = (base, end);
    }

    /// Where the job's range of heap `i` ended, if it was of the buffer at
    /// `base`; forgotten either way (the flip moves the heap on).
    fn job_end(&self, i: usize, base: usize) -> Option<usize> {
        if heap_events_fast() && i < 3 {
            let of = self.heaps_atomic[i][0].swap(0, Ordering::AcqRel);
            let end = self.heaps_atomic[i][1].swap(0, Ordering::Relaxed);
            return (of == base && base != 0).then_some(end);
        }
        let (of, end) = std::mem::take(&mut self.heaps.lock().unwrap_or_else(PoisonError::into_inner)[i]);
        (of == base && base != 0).then_some(end)
    }

    /// The transient pool, once the title has made it.
    fn pool(&self, t: &HeapEvents, image: usize) -> Option<&Pool> {
        if let Some(pool) = self.pool.get() {
            return Some(pool);
        }
        let tp = &t.transient;
        // SAFETY: the title's globals, aligned, in its mapped image; written
        // once by `transient_pool_init` before any page is handed out.
        let (base, page, count) = unsafe {
            (
                global::<usize>(image + tp.pool_base),
                global::<u32>(image + tp.page_size) as usize,
                global::<u32>(image + tp.page_count) as usize,
            )
        };
        if base == 0 || page == 0 || count == 0 {
            return None;
        }
        let marks = (0..count).map(|_| AtomicUsize::new(0)).collect();
        let _ = self.pool.set(Pool { base, page, marks });
        self.pool.get()
    }
}

/// `XIAOHU_SKIP_TITLE_CLWB` (alias `VICTORY_SKIP_TITLE_CLWB`, default OFF):
/// while the graphics heap is fed, skip running the title's `clwb` cache-line
/// write-back loop in `xmem_cache_writeback_range` after recording the range.
fn skip_title_clwb() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_SKIP_TITLE_CLWB", "VICTORY_SKIP_TITLE_CLWB")
            .unwrap_or(false)
    })
}

static CLWB_SKIPPED: AtomicU64 = AtomicU64::new(0);
static CLWB_SKIPPED_BYTES: AtomicU64 = AtomicU64::new(0);

/// Return value left in `rax` by retail `xmem_cache_writeback_range(address, len)`:
/// its opening `lea rax, [rdx + rcx - 1]` computes the address of the final byte,
/// wrapping identically to x64 `lea`.
#[inline]
const fn writeback_return_value(address: usize, len: usize) -> u64 {
    address.wrapping_add(len).wrapping_sub(1) as u64
}

/// In place of `xmem_cache_writeback_range(address, len)`: the range is
/// final; a range from the current base of a heap the job writes back is
/// the job's (no other writer starts there), and its end is that heap's
/// mark. Then the function, unless `SKIP_CLWB` is active while the heap is fed.
extern "system" fn written_back<const FAST_UNBATCHED: bool, const SKIP_CLWB: bool>(
    address: usize,
    len: usize,
) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize) -> u64 = unsafe { original(WRITEBACK) };
    if !heapfeed::on() {
        return original(address, len);
    }
    if let Some((t, image)) = TABLE.get() {
        if len > 0 {
            if FAST_UNBATCHED || !(drawpacket_batch_on() && len <= DP_BATCH_MAX_LEN && dp_batch_push(address, len)) {
                heapfeed::written(address, len, Event::WriteBack);
            }
        }
        if FAST_UNBATCHED || heap_events_fast() {
            let n = WRITEBACK_BASE_COUNT.load(Ordering::Relaxed);
            for i in 0..n {
                let addr = WRITEBACK_BASE_ADDRS[i].load(Ordering::Relaxed);
                // SAFETY: precomputed title global address (`image + f.base + 8 * heap`).
                let base: usize = unsafe { global(addr) };
                if base != 0 && base == address {
                    MARKS.job_wrote(i, base, address + len);
                }
            }
        } else {
            let f = &t.frame_heaps;
            for (i, &heap) in f.written_back.iter().enumerate() {
                // SAFETY: the title's global, eight bytes per heap.
                let base: usize = unsafe { global(image + f.base + size_of::<u64>() * heap) };
                if base != 0 && base == address {
                    MARKS.job_wrote(i, base, address + len);
                }
            }
        }
        if SKIP_CLWB && heapfeed::on() {
            let skipped = CLWB_SKIPPED.fetch_add(1, Ordering::Relaxed) + 1;
            let bytes = CLWB_SKIPPED_BYTES.fetch_add(len as u64, Ordering::Relaxed) + len as u64;
            if skipped == 1 || (skipped >= 4096 && skipped.is_power_of_two()) {
                tracing::info!(
                    skipped,
                    bytes,
                    "heap_events: skipped title clwb write-back loop while heap is fed (XIAOHU_SKIP_TITLE_CLWB)"
                );
            }
            return writeback_return_value(address, len);
        }
    }
    original(address, len)
}

/// In place of `frameheap_flip()`: before the function, the bottom-up
/// ranges of heaps 1 to 3 that the job did not write back (from its mark,
/// or from the base without one, to the bottom cursor), the buffers of
/// heaps 4 and 5 as the card's own, the transient pool, and the flip.
extern "system" fn flipping() -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn() -> u64 = unsafe { original(FLIP) };
    // The tick's frame is built: its number goes to the render thread.
    xiaohu_hle::reflex::frame_built();
    xiaohu_hle::xell::frame_built();
    if !heapfeed::on() {
        return original();
    }
    if let Some((t, image)) = TABLE.get() {
        // SAFETY: the table's globals of this image; the flip runs on the
        // update thread with the render thread idle, so each heap's base and
        // cursors are those of the ending frame.
        unsafe { flip_ranges(t, *image) };
        let flips = FLIPS.fetch_add(1, Ordering::Relaxed) + 1;
        if flips % FLIPS_PER_LINE == 0 {
            print_seen();
            crate::material_room::tell();
        }
    }
    original()
}

/// The names of the frame heaps' buffers, by heap and buffer slot, for the
/// check's report.
const FRAME_HEAP_BUFFERS: [[&str; 3]; 6] = [
    ["frame heap 0, buffer 0", "frame heap 0, buffer 1", "frame heap 0, buffer 2"],
    ["frame heap 1, buffer 0", "frame heap 1, buffer 1", "frame heap 1, buffer 2"],
    ["frame heap 2, buffer 0", "frame heap 2, buffer 1", "frame heap 2, buffer 2"],
    ["frame heap 3, buffer 0", "frame heap 3, buffer 1", "frame heap 3, buffer 2"],
    ["frame heap 4, buffer 0", "frame heap 4, buffer 1", "frame heap 4, buffer 2"],
    ["frame heap 5, buffer 0", "frame heap 5, buffer 1", "frame heap 5, buffer 2"],
];

/// # Safety
/// `t` is the table of the image at `image`, whose frame heaps and pool are
/// laid out.
unsafe fn flip_ranges(t: &HeapEvents, image: usize) {
    let f = &t.frame_heaps;
    for (i, &heap) in f.written_back.iter().enumerate() {
        // SAFETY: by the contract, eight bytes per heap each; the state's
        // low dword is the bottom cursor.
        let (base, state) = unsafe {
            (
                global::<usize>(image + f.base + size_of::<u64>() * heap),
                global::<u64>(image + f.state + size_of::<u64>() * heap),
            )
        };
        let start = MARKS.job_end(i, base).unwrap_or(base);
        let end = base + (state as u32) as usize;
        if base != 0 && end > start {
            heapfeed::written(start, end - start, Event::Flip);
        }
    }
    let mut cards = Vec::with_capacity(f.cards.len() * f.buffer_slots);
    for &heap in &f.cards {
        // SAFETY: by the contract, a u32 per heap each and the heap's
        // buffer slots.
        unsafe {
            let count = (global::<u32>(image + f.counts + size_of::<u32>() * heap) as usize).min(f.buffer_slots);
            let size = global::<u32>(image + f.sizes + size_of::<u32>() * heap) as usize;
            for slot in 0..count {
                let buffer: usize = global(image + f.buffers + f.buffer_stride * heap + size_of::<u64>() * slot);
                if buffer != 0 && size != 0 {
                    cards.push((buffer, buffer + size));
                }
            }
        }
    }
    heapfeed::cards_own(&cards);
    // The heap's parts by name, for the check's report: every buffer of
    // frame heaps 1 to 5 and the gpupool region.
    let mut parts = Vec::with_capacity(FRAME_HEAP_BUFFERS.len() * f.buffer_slots + 1);
    for (heap, names) in FRAME_HEAP_BUFFERS.iter().enumerate().skip(1) {
        // SAFETY: by the contract, as above.
        unsafe {
            let count = (global::<u32>(image + f.counts + size_of::<u32>() * heap) as usize).min(f.buffer_slots);
            let size = global::<u32>(image + f.sizes + size_of::<u32>() * heap) as usize;
            for (slot, &name) in names.iter().enumerate().take(count) {
                let buffer: usize = global(image + f.buffers + f.buffer_stride * heap + size_of::<u64>() * slot);
                if buffer != 0 && size != 0 {
                    parts.push(heapfeed::Region { name, from: buffer, to: buffer + size });
                }
            }
        }
    }
    // SAFETY: by the contract: the gpupool region's address and size.
    let (pool, bytes) = unsafe { (global::<usize>(image + f.gpupool), global::<u64>(image + f.gpupool_size) as usize) };
    if pool != 0 && bytes != 0 {
        parts.push(heapfeed::Region { name: "the gpupool region", from: pool, to: pool + bytes });
    }
    heapfeed::regions(&parts);
    let tp = &t.transient;
    // SAFETY: by the contract.
    let (pool, bytes) = unsafe { (global::<usize>(image + tp.pool_base), global::<u64>(image + tp.pool_size) as usize) };
    heapfeed::transient_pool((pool, pool + bytes));
    heapfeed::flipped();
}

/// The line of what the detours saw ([`SEEN`]).
fn print_seen() {
    let n = |i: usize| SEEN[i].load(Ordering::Relaxed);
    tracing::debug!(
        "heap events: since the start: page walks stopped at the pool's length {}, pages or cursors outside the \
         pool {}, marks of a page's earlier lifetime {}; bytes below the trimmed cursor at the nested enqueue: \
         kicks {}, ends of phase {}; transient bytes allocated inside an async kick {}; material binds ended while a \
         material setter ran {}, waiting for a setter of the bound material {}, record pool overflows {}, objects left out of a full instance list {}",
        n(WALK_STOPPED),
        n(OUTSIDE),
        n(STALE_MARK),
        n(KICK_BELOW_TRIM),
        n(END_PHASE_BELOW_TRIM),
        n(ASYNC_KICK_ALLOCATED),
        n(BIND_WHILE_SETTING),
        n(BIND_WAITED),
        crate::record_room::refused(),
        crate::instance_room::refused(),
    );
    print_compute();
}

/// The line of [`COMPUTE`]: in the log of every run when its pages have
/// doubled since it was last there, or are more and 20 calls have passed (one
/// each [`FLIPS_PER_LINE`] flips).
fn print_compute() {
    // The pages at the line before and the calls since; the update thread's.
    static SAID: AtomicU64 = AtomicU64::new(0);
    static CALLS: AtomicU64 = AtomicU64::new(0);
    let n = |i: usize| COMPUTE[i].load(Ordering::Relaxed);
    let (pages, said) = (n(TAKEN_PAGES) + n(KEPT_PAGES), SAID.load(Ordering::Relaxed));
    let calls = CALLS.fetch_add(1, Ordering::Relaxed);
    if pages == said || (pages < 2 * said && calls < 20) {
        return;
    }
    SAID.store(pages, Ordering::Relaxed);
    CALLS.store(0, Ordering::Relaxed);
    tracing::info!(
        "heap events: async compute, since the start: {} kicks, {} batches; pages left and still held when a batch \
         reads them: {} taken for the batch ({:.2} MB), {} kept at the kick before ({:.2} MB); {} \
         (XIAOHU_COMPUTE_PAGES)",
        n(ASYNC_KICKS),
        n(ASYNC_BATCHES),
        n(TAKEN_PAGES),
        n(TAKEN_PAGES + 1) as f64 / 1e6,
        n(KEPT_PAGES),
        n(KEPT_PAGES + 1) as f64 / 1e6,
        if compute_pages() { "they went up with it" } else { "they did NOT go up with it" },
    );
}

/// Each page on the freed chains of a batch's entries, the pages the title
/// releases with the batch: `each(pool, memory, page size)`.
///
/// # Safety
/// `batch` is a submit batch the title passed to an enqueue or a discard,
/// alive for the call, laid out as the table says; `t` is the table of the
/// image at `image`.
unsafe fn walk_freed(t: &HeapEvents, image: usize, batch: usize, each: impl FnMut(Option<&Pool>, usize, usize)) {
    let tp = &t.transient;
    // SAFETY: by the contract.
    unsafe { walk_pages(t, image, batch, tp.entry_freed_at, tp.page_next_at, each) };
}

/// Each page on one chain of a batch's entries: the chain whose head is at
/// `head_at` of an entry and whose link is at `next_at` of a page record.
///
/// # Safety
/// As [`walk_freed`]; the two offsets are those of one of an entry's page
/// chains.
unsafe fn walk_pages(
    t: &HeapEvents,
    image: usize,
    batch: usize,
    head_at: usize,
    next_at: usize,
    each: impl FnMut(Option<&Pool>, usize, usize),
) {
    let pool = MARKS.pool(t, image);
    // SAFETY: by the contract.
    unsafe { walk_pages_with_pool(t, image, pool, batch, head_at, next_at, each) };
}

unsafe fn walk_pages_with_pool(
    t: &HeapEvents,
    image: usize,
    pool: Option<&Pool>,
    batch: usize,
    head_at: usize,
    next_at: usize,
    mut each: impl FnMut(Option<&Pool>, usize, usize),
) {
    let tp = &t.transient;
    // SAFETY: by the contract, the title's global.
    let page = pool.map_or_else(|| unsafe { global::<u32>(image + tp.page_size) } as usize, |p| p.page);
    if batch == 0 || page == 0 {
        return;
    }
    // A page is on one chain at a time.
    let most = pool.map_or(WALK_GUARD, |p| p.marks.len());
    let (mut entries, mut pages) = (0, 0);
    // SAFETY: by the contract: the batch's entries and their freed page
    // chains, each ending at 0, every link read only when not 0.
    unsafe {
        let mut entry: usize = load(batch + tp.batch_entries_at);
        while entry != 0 {
            entries += 1;
            if entries > WALK_GUARD {
                seen(WALK_STOPPED, 1);
                return;
            }
            let mut record: usize = load(entry + head_at);
            while record != 0 {
                pages += 1;
                if pages > most {
                    seen(WALK_STOPPED, 1);
                    return;
                }
                each(pool, load(record + tp.page_memory_at), page);
                record = load(record + next_at);
            }
            entry = load(entry + tp.entry_next_at);
        }
    }
}

/// What a keep-enqueue's context holds at its nested enqueue: its kept
/// page's memory (0: none), and the page it kept at its keep-enqueue
/// before with the cursor it had there, if it has left that page since.
///
/// `by_mark`: a compute batch's, which may be enqueued on another thread
/// while its context records on, so that the context is not asked. The
/// batch's own kick has set the kept page's mark before it handed the batch
/// on, and nothing clears it before the page's release.
#[derive(Clone, Copy, Default)]
struct Held {
    kept: usize,
    left: Option<(usize, usize)>,
    by_mark: bool,
}

impl Held {
    /// Whether the page at `memory`, first taken for the batch, is the one
    /// its context kept: its kick told what the batch reads of it.
    fn keeps(&self, pool: Option<&Pool>, memory: usize) -> bool {
        if self.by_mark {
            pool.and_then(|p| p.mark(memory)).is_some_and(|m| m.load(Ordering::Acquire) != 0)
        } else {
            memory == self.kept
        }
    }
}

/// The range of the page kept at the kick before, with the cursor it had
/// there, if it is not released yet: its mark is still that cursor.
fn left_range(pool: Option<&Pool>, (memory, cursor): (usize, usize)) -> Option<(usize, usize)> {
    let mark = pool?.mark(memory)?;
    (cursor > memory && mark.load(Ordering::Acquire) == cursor).then_some((memory, cursor - memory))
}

/// Inline flat table for `LAST_KEPT` (the title has <= 9 contexts): avoids
/// `BTreeMap` heap node allocations and pointer chasing under the lock.
const LAST_KEPT_INLINE: usize = 16;

struct LastKeptFlat {
    len: usize,
    entries: [(usize, (usize, usize)); LAST_KEPT_INLINE],
    spill: Vec<(usize, (usize, usize))>,
}

impl LastKeptFlat {
    const fn new() -> Self {
        Self {
            len: 0,
            entries: [(0, (0, 0)); LAST_KEPT_INLINE],
            spill: Vec::new(),
        }
    }

    fn insert(&mut self, key: usize, val: (usize, usize)) -> Option<(usize, usize)> {
        for i in 0..self.len {
            if self.entries[i].0 == key {
                return Some(std::mem::replace(&mut self.entries[i].1, val));
            }
        }
        for (k, v) in &mut self.spill {
            if *k == key {
                return Some(std::mem::replace(v, val));
            }
        }
        if self.len < LAST_KEPT_INLINE {
            self.entries[self.len] = (key, val);
            self.len += 1;
        } else {
            self.spill.push((key, val));
        }
        None
    }

    fn remove(&mut self, key: usize) -> Option<(usize, usize)> {
        for i in 0..self.len {
            if self.entries[i].0 == key {
                let prev = self.entries[i].1;
                self.len -= 1;
                self.entries[i] = self.entries[self.len];
                return Some(prev);
            }
        }
        if let Some(pos) = self.spill.iter().position(|(k, _)| *k == key) {
            return Some(self.spill.swap_remove(pos).1);
        }
        None
    }
}

/// Per context (its page state's address): the page it kept at its last
/// keep-enqueue of the graphics queue and its cursor there, which is that
/// page's mark until the page is released.
static LAST_KEPT: Mutex<BTreeMap<usize, (usize, usize)>> = Mutex::new(BTreeMap::new());
static LAST_KEPT_FLAT: Mutex<LastKeptFlat> = Mutex::new(LastKeptFlat::new());

/// The same of the async compute contexts at their last kick, but with the
/// page's record in place of its memory. Apart from the graphics contexts',
/// so that no key and no lock is shared.
static LAST_KEPT_COMPUTE: Mutex<LastKeptFlat> = Mutex::new(LastKeptFlat::new());

#[inline(always)]
fn page_bloom_bit(memory: usize) -> u64 {
    1u64 << (((memory >> 16) ^ (memory >> 22)) & 63)
}

/// The pages a batch names, at its enqueue. Its freed pages are final: each
/// goes up whole, or below its mark if it was kicked (the bytes above went
/// up at the kicks), and its mark is forgotten. So are the pages its context
/// retired and still holds: a context changes page when the current one is
/// full and drops only its own reference to the old one
/// (`transient_alloc_new_page`), while every constants block bound from it
/// keeps one until its slot is bound again or the context closes
/// (`gctx_release_slot_page_refs`, which no kick calls). Such a page is on
/// no freed chain and is not the kept page, and the lists a kick enqueues
/// read it: with the map on screen the post-processing chain's constants
/// lie at the top of a task's first page, the map's draws fill the pages
/// after it, and the kick that follows posts the chain's lists, whose
/// constants the card then read as the page's earlier lifetime had left
/// them (one run: in 174 of 299 map frames, the title's bytes right at
/// the bind and at the submission). The title names those pages at the
/// enqueue: every page first taken since the context's enqueue before is
/// on a chain of the batch's entries (`transient_page_take`), and the one
/// other page written since then is the page kept there, which the layer
/// knows by its mark. Each that is neither freed nor kept goes up, whole,
/// or below its mark: nothing but the CPU writes a page of the pool, and
/// below a retired page's last cursor lie bytes no list of this lifetime
/// reads. Its release later sends it again.
///
/// `retired` takes the pages retired and still held.
///
/// # Safety
/// As [`walk_freed`].
unsafe fn enqueue_pages(t: &HeapEvents, image: usize, batch: usize, held: Held, mut retired: Retired) {
    let tp = &t.transient;
    if heapfeed::heap_event_batch() {
        const FREED_INLINE: usize = 16;
        let mut freed_inline = [0usize; FREED_INLINE];
        let mut freed_n = 0usize;
        let mut freed_bloom = 0u64;
        let mut freed_spill: Vec<usize> = Vec::new();
        let mut released = StackBatch::<32>::new(Event::TransientRelease);
        let fast = heap_events_fast();
        let pool = if fast { MARKS.pool(t, image) } else { None };
        // SAFETY: by the contract.
        unsafe {
            let mut on_freed = |pool: Option<&Pool>, memory: usize, page: usize| {
                if freed_n < FREED_INLINE {
                    freed_inline[freed_n] = memory;
                    freed_n += 1;
                } else {
                    freed_spill.push(memory);
                }
                freed_bloom |= page_bloom_bit(memory);
                if let Some((addr, len)) = release_page_range(pool, memory, page) {
                    released.push(addr, len);
                }
            };
            if fast {
                walk_pages_with_pool(t, image, pool, batch, tp.entry_freed_at, tp.page_next_at, on_freed);
            } else {
                walk_freed(t, image, batch, &mut on_freed);
            }
            released.flush();
            let on_taken = |pool: Option<&Pool>, memory: usize, page: usize| {
                if memory != 0 && !held.keeps(pool, memory) {
                    let maybe_freed = !fast || (freed_bloom & page_bloom_bit(memory)) != 0;
                    if !maybe_freed
                        || (!freed_inline[..freed_n].contains(&memory)
                            && (freed_spill.is_empty() || !freed_spill.contains(&memory)))
                    {
                        retired.push(memory, page, TAKEN_PAGES);
                    }
                }
            };
            if fast {
                walk_pages_with_pool(t, image, pool, batch, tp.entry_taken_at, tp.page_next_taken_at, on_taken);
            } else {
                walk_pages(t, image, batch, tp.entry_taken_at, tp.page_next_taken_at, on_taken);
            }
        }
        if let Some(left) = held.left
            && let Some((memory, len)) = left_range(if fast { pool } else { MARKS.pool(t, image) }, left)
        {
            retired.push(memory, len, KEPT_PAGES);
        }
        retired.flush();
        return;
    }
    let mut freed = Vec::new();
    // SAFETY: by the contract.
    unsafe {
        walk_freed(t, image, batch, |pool, memory, page| {
            freed.push(memory);
            release_page(pool, memory, page);
        });
        walk_pages(t, image, batch, tp.entry_taken_at, tp.page_next_taken_at, |pool, memory, page| {
            if memory != 0 && !held.keeps(pool, memory) && !freed.contains(&memory) {
                retired.push(memory, page, TAKEN_PAGES);
            }
        });
    }
    // The page kept at the keep-enqueue before, left since and not released
    // with this batch (its mark is still that cursor).
    if let Some(left) = held.left
        && let Some((memory, len)) = left_range(MARKS.pool(t, image), left)
    {
        retired.push(memory, len, KEPT_PAGES);
    }
    retired.flush();
}

/// Computes the byte range `(memory, len)` to upload for a released page and
/// resets its mark.
fn release_page_range(pool: Option<&Pool>, memory: usize, page: usize) -> Option<(usize, usize)> {
    if memory == 0 {
        seen(OUTSIDE, 1);
        return None;
    }
    let end = memory + page;
    let mark = match pool.and_then(|p| p.mark(memory)) {
        Some(mark) => mark.swap(0, Ordering::AcqRel),
        None => {
            seen(OUTSIDE, 1);
            0
        }
    };
    let top = match mark {
        0 => end,
        m if (memory..=end).contains(&m) => m,
        _ => {
            seen(STALE_MARK, 1);
            end
        }
    };
    (top > memory).then_some((memory, top - memory))
}

/// One released page at `memory`, `page` bytes.
fn release_page(pool: Option<&Pool>, memory: usize, page: usize) {
    if let Some((addr, len)) = release_page_range(pool, memory, page) {
        tell(&[(addr, len)], Event::TransientRelease);
    }
}

/// A context's page state as it stands.
#[derive(Clone, Copy)]
struct PageState {
    /// The page record (0: no page), the page's memory and the cursor.
    record: usize,
    memory: usize,
    cursor: usize,
    /// The bytes left below the cursor.
    left: usize,
}

/// # Safety
/// `cmdbuf` is a context's page state, laid out as `t` says.
unsafe fn page_state(t: &HeapEvents, cmdbuf: usize) -> PageState {
    let tp = &t.transient;
    // SAFETY: by the contract; the record's memory read only when there is
    // a record.
    unsafe {
        let record: usize = load(cmdbuf + tp.page_at);
        PageState {
            record,
            memory: if record == 0 { 0 } else { load(record + tp.page_memory_at) },
            cursor: load(cmdbuf + tp.cursor_at),
            left: load::<u32>(cmdbuf + tp.left_at) as usize,
        }
    }
}

/// Where a cursor stands after the trim before a keep-enqueue.
fn trimmed(t: &HeapEvents, state: PageState) -> usize {
    state.cursor - (state.cursor % t.transient.trim).min(state.left)
}

/// The kept page of `cmdbuf` as it stands: from its cursor up to its mark,
/// or to its end without one, is final, and the mark moves to the cursor.
/// The state read, if the context has a page in the pool.
///
/// # Safety
/// As [`page_state`]; `t` is the table of the image at `image`.
unsafe fn kept(t: &HeapEvents, image: usize, cmdbuf: usize) -> Option<PageState> {
    // SAFETY: by the contract.
    let state = unsafe { page_state(t, cmdbuf) };
    if state.record == 0 {
        return None;
    }
    let pool = MARKS.pool(t, image)?;
    let end = state.memory + pool.page;
    if state.memory == 0 || !(state.memory..=end).contains(&state.cursor) {
        seen(OUTSIDE, 1);
        return None;
    }
    // A page outside the pool has no mark: its kicks and its release each
    // tell it whole.
    let previous = match pool.mark(state.memory) {
        Some(mark) => mark.swap(state.cursor, Ordering::AcqRel),
        None => {
            seen(OUTSIDE, 1);
            0
        }
    };
    let top = match previous {
        0 => end,
        m if (state.cursor..=end).contains(&m) => m,
        _ => {
            seen(STALE_MARK, 1);
            end
        }
    };
    if top > state.cursor {
        tell(&[(state.cursor, top - state.cursor)], Event::TransientKick);
    }
    Some(state)
}

/// A keep-enqueue of the graphics queue running on this thread: its
/// context's page state, that state at the outer function's entry, and the
/// count of [`SEEN`] for the cursor's fall beyond the trim.
#[derive(Clone, Copy)]
struct Keeping {
    cmdbuf: usize,
    entry: PageState,
    below_trim: usize,
}

thread_local! {
    /// The keep-enqueue this thread is in, until the nested enqueue takes
    /// it or the outer function returns.
    static KEEPING: Cell<Option<Keeping>> = const { Cell::new(None) };
}

/// The note of a keep-enqueue, cleared when the outer function returns.
struct KeepNote(Option<Keeping>);

impl KeepNote {
    fn new(keeping: Keeping) -> Self {
        KeepNote(KEEPING.replace(Some(keeping)))
    }
}

impl Drop for KeepNote {
    fn drop(&mut self) {
        KEEPING.set(self.0);
    }
}

/// The note for a keep-enqueue of `cmdbuf` at the outer function's entry.
///
/// # Safety
/// As [`page_state`].
unsafe fn keep_note(t: &HeapEvents, cmdbuf: usize, below_trim: usize) -> KeepNote {
    // SAFETY: by the contract.
    KeepNote::new(Keeping { cmdbuf, entry: unsafe { page_state(t, cmdbuf) }, below_trim })
}

/// At the nested enqueue of a keep-enqueue on this thread (after the list
/// close and the trim, before anything is posted): the kept page from the
/// cursor as it stands now, and how far the cursor fell beyond the trim
/// since the outer entry, on the same page. What the context holds, for
/// [`enqueue_pages`].
///
/// # Safety
/// As [`kept`]; the note's page state is the title's, alive while the
/// outer function runs.
unsafe fn kept_at_enqueue(t: &HeapEvents, image: usize, keeping: Keeping) -> Held {
    // SAFETY: by the contract.
    let now = unsafe { kept(t, image, keeping.cmdbuf) };
    let before = if heap_events_fast() {
        let mut last = LAST_KEPT_FLAT.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(now) = now else {
            last.remove(keeping.cmdbuf);
            return Held::default();
        };
        last.insert(keeping.cmdbuf, (now.memory, now.cursor))
    } else {
        let mut last = LAST_KEPT.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(now) = now else {
            last.remove(&keeping.cmdbuf);
            return Held::default();
        };
        last.insert(keeping.cmdbuf, (now.memory, now.cursor))
    };
    let Some(now) = now else {
        return Held::default();
    };
    if now.record == keeping.entry.record {
        let expected = trimmed(t, keeping.entry);
        if now.cursor < expected {
            seen(keeping.below_trim, (expected - now.cursor) as u64);
        }
    }
    Held { kept: now.memory, left: before.filter(|b| b.0 != now.memory), by_mark: false }
}

/// In place of `frame_gpuqueue_enqueue_lists(batch, ...)`: a keep-enqueue
/// this thread is in reports its context's kept page; the batch's freed
/// pages are final, and the pages its context retired and still holds
/// ([`enqueue_pages`]); then the function.
extern "system" fn enqueueing_lists(batch: usize, b: usize, c: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { original(ENQUEUE_LISTS) };
    if !heapfeed::on() {
        return original(batch, b, c);
    }
    if let Some((t, image)) = TABLE.get() {
        // SAFETY: the context of the keep-enqueue this call is nested in,
        // on this thread.
        let held = KEEPING.take().map_or_else(Held::default, |keeping| unsafe { kept_at_enqueue(t, *image, keeping) });
        // SAFETY: the batch the title passed, alive for this call.
        unsafe { enqueue_pages(t, *image, batch, held, Retired::new(None)) };
    }
    original(batch, b, c)
}

/// A compute queue's batch at its enqueue: its freed pages, and the pages
/// its context took for it, left and still holds ([`enqueue_pages`]; a
/// compute context binds and holds its constants' pages as a graphics one
/// does, and its kick lets go of none). Not the kept page: the kick
/// told it from its cursor up, which is all the batch reads of it, and the
/// context may be writing below. What it writes there goes up at its next
/// kick, when it leaves the page or at the release, each before the batch
/// that reads it. A batch from a context's close has no page held: all are
/// on its freed chains.
///
/// # Safety
/// As [`walk_freed`].
unsafe fn compute_enqueued(t: &HeapEvents, image: usize, batch: usize, way: ComputeWay) {
    COMPUTE[ASYNC_BATCHES].fetch_add(1, Ordering::Relaxed);
    let held = Held { by_mark: true, ..Held::default() };
    // SAFETY: by the contract.
    unsafe { enqueue_pages(t, image, batch, held, Retired::new(Some(way))) };
}

/// In place of `frame_gpuqueue_enqueue_batch(queue, batch, ...)`: the
/// batch's pages ([`compute_enqueued`]); then the function.
extern "system" fn enqueueing_batch(queue: usize, batch: usize, c: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { original(ENQUEUE_BATCH) };
    if !heapfeed::on() {
        return original(queue, batch, c);
    }
    if let Some((t, image)) = TABLE.get() {
        // SAFETY: the batch the title passed, alive for this call.
        unsafe { compute_enqueued(t, *image, batch, compute_way()) };
    }
    original(queue, batch, c)
}

/// In place of `frame_gpuqueue_discard_batch_items_q(queue, batch)`: the
/// pages on the batch's freed chains go back to the free list unexecuted;
/// nothing goes up (no list reads them), and their marks are forgotten so
/// that none outlives the release. Then the function.
extern "system" fn discarding(queue: usize, batch: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize) -> u64 = unsafe { original(DISCARD_BATCH) };
    if !heapfeed::on() {
        return original(queue, batch);
    }
    if let Some((t, image)) = TABLE.get() {
        // SAFETY: the batch the title passed, alive for this call.
        unsafe {
            walk_freed(t, *image, batch, |pool, memory, _| {
                if let Some(mark) = pool.and_then(|p| p.mark(memory)) {
                    mark.store(0, Ordering::Release);
                }
            })
        };
    }
    original(queue, batch)
}

/// In place of `gctx_kick_q(cmdbuf, &token, ctx)`: the kick is noted on
/// this thread for the nested `frame_gpuqueue_enqueue_lists`, which
/// reports the kept page after the close and the trim; then the function.
extern "system" fn kicking(cmdbuf: usize, token: usize, ctx: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { original(KICK) };
    if !heapfeed::on() {
        return original(cmdbuf, token, ctx);
    }
    // SAFETY: the context's page state the title passed, alive for this
    // call.
    let _note = TABLE.get().map(|(t, _)| unsafe { keep_note(t, cmdbuf, KICK_BELOW_TRIM) });
    original(cmdbuf, token, ctx)
}

/// In place of `gctx_end_phase_submit(ctx)`: when the context's flag says
/// it enqueues, as [`kicking`] for its page state; then the function.
extern "system" fn phase_submitting(ctx: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize) -> u64 = unsafe { original(END_PHASE_SUBMIT) };
    if !heapfeed::on() {
        return original(ctx);
    }
    let _note = TABLE.get().and_then(|(t, _)| {
        let tp = &t.transient;
        // SAFETY: the context the title passed, alive for this call: its
        // flag byte and its page state.
        unsafe {
            (load::<u8>(ctx + tp.submit_flag_at) == tp.submit_flag)
                .then(|| keep_note(t, ctx + tp.context_cmdbuf_at, END_PHASE_BELOW_TRIM))
        }
    });
    original(ctx)
}

/// An async compute context's kick, before its batch is handed on: the kept
/// page ([`kept`]), and the page kept at its kick before, below the cursor it
/// had there, if the context has left it since and still holds it. That page
/// is on no chain of the batch: it was taken for an earlier one. Without a
/// reference left it is on the batch's freed chain and goes up with that
/// (the references are the context's own, counted on its thread). The state
/// of the kept page.
///
/// # Safety
/// As [`kept`], on the context's thread.
unsafe fn compute_kicked(t: &HeapEvents, image: usize, cmdbuf: usize, way: ComputeWay) -> Option<PageState> {
    if COMPUTE[ASYNC_KICKS].fetch_add(1, Ordering::Relaxed) == 0 {
        tracing::info!("heap events: the first kick of an async compute context (XIAOHU_COMPUTE_PAGES)");
    }
    // SAFETY: by the contract.
    let now = unsafe { kept(t, image, cmdbuf) };
    let before = keep_compute(cmdbuf, now);
    if let Some((record, cursor)) = before
        && now.is_none_or(|now| now.record != record)
    {
        let tp = &t.transient;
        // SAFETY: a page record of the title's, which are made once and stay.
        let (memory, held) =
            unsafe { (load::<usize>(record + tp.page_memory_at), load::<u32>(record + tp.page_refs_at) != 0) };
        if held && let Some((memory, len)) = left_range(MARKS.pool(t, image), (memory, cursor)) {
            let mut retired = Retired::new(Some(way));
            retired.push(memory, len, KEPT_PAGES);
            retired.flush();
        }
    }
    now
}

/// The page a compute context keeps now, for its next kick; the one before,
/// its record and its cursor.
fn keep_compute(cmdbuf: usize, now: Option<PageState>) -> Option<(usize, usize)> {
    let mut last = LAST_KEPT_COMPUTE.lock().unwrap_or_else(PoisonError::into_inner);
    match now {
        Some(now) => last.insert(cmdbuf, (now.record, now.cursor)),
        None => last.remove(cmdbuf),
    }
}

/// In place of `cctx_kick_async_q(cmdbuf, &token, cctx)`: what the context
/// kept and left is final from the cursor at entry ([`compute_kicked`]; the
/// batch may be enqueued on another thread before the function returns);
/// then the function, and if the cursor fell beyond the trim meanwhile on
/// the same page, those bytes too, counted, with the mark lowered to the
/// cursor.
extern "system" fn kicking_async(cmdbuf: usize, token: usize, cctx: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { original(KICK_ASYNC) };
    if !heapfeed::on() {
        return original(cmdbuf, token, cctx);
    }
    let Some((t, image)) = TABLE.get() else {
        return original(cmdbuf, token, cctx);
    };
    // SAFETY: the context's page state the title passed, alive for this
    // call and after it (its context's).
    let entry = unsafe { compute_kicked(t, *image, cmdbuf, compute_way()) };
    let result = original(cmdbuf, token, cctx);
    if let Some(entry) = entry {
        // SAFETY: as above.
        let now = unsafe { page_state(t, cmdbuf) };
        let expected = trimmed(t, entry);
        if now.record == entry.record && now.cursor < expected {
            tell(&[(now.cursor, entry.cursor - now.cursor)], Event::TransientKick);
            if let Some(mark) = MARKS.pool(t, *image).and_then(|p| p.mark(entry.memory)) {
                mark.store(now.cursor, Ordering::Release);
            }
            keep_compute(cmdbuf, Some(now));
            seen(ASYNC_KICK_ALLOCATED, (expected - now.cursor) as u64);
        }
    }
    result
}

/// A material's instances as its structures hold them now.
struct Instances {
    /// S, the handles H (0: none), the blocks n and the table's slots t.
    shader: usize,
    handles: usize,
    blocks: usize,
    slots: usize,
}

/// # Safety
/// `material` is 0 or a material the title passed, alive for the call, laid
/// out as `t` says.
unsafe fn instances(t: &HeapEvents, material: usize) -> Option<Instances> {
    let m = &t.materials;
    if material == 0 {
        return None;
    }
    // SAFETY: by the contract: P at +0, S at P+0, each read only when not 0.
    unsafe {
        let p: usize = load(material);
        if p == 0 {
            return None;
        }
        let shader: usize = load(p);
        if shader == 0 {
            return None;
        }
        Some(Instances {
            shader,
            handles: load(material + m.handles_at),
            blocks: usize::from(load::<u8>(shader + m.block_count_at)),
            slots: usize::from(load::<u8>(p + m.table_slots_at)),
        })
    }
}

/// Handle `i` of the instances (its pointer at +0).
fn handle(t: &HeapEvents, of: &Instances, i: usize) -> usize {
    of.handles + t.materials.handle * i
}

/// # Safety
/// `of` was read by [`instances`] with handles; handle `i` exists.
unsafe fn stamp(t: &HeapEvents, of: &Instances, i: usize) -> u64 {
    // SAFETY: by the contract.
    unsafe { load(handle(t, of, i) + t.materials.stamp_at) }
}

/// Block `k`'s instance is final.
///
/// # Safety
/// `of` was read by [`instances`] with handles.
unsafe fn block_written(t: &HeapEvents, of: &Instances, k: usize) {
    if k >= of.blocks {
        return;
    }
    // SAFETY: by the contract: handle k of n, and the shader's sizes (u16
    // each), read only when not 0.
    unsafe {
        let sizes: usize = load(of.shader + t.materials.block_sizes_at);
        if sizes == 0 {
            return;
        }
        let size = usize::from(load::<u16>(sizes + size_of::<u16>() * k));
        let ptr: usize = load(handle(t, of, k));
        if ptr != 0 && size != 0 {
            heapfeed::written(ptr, size, Event::Material);
        }
    }
}

/// The texture-index table's instance is final.
///
/// # Safety
/// `of` was read by [`instances`] with handles.
unsafe fn table_written(t: &HeapEvents, of: &Instances) {
    if of.slots == 0 {
        return;
    }
    // SAFETY: by the contract: with slots, the handles are n + 1 and the
    // table's is H[n].
    let ptr: usize = unsafe { load(handle(t, of, of.blocks)) };
    if ptr != 0 {
        heapfeed::written(ptr, t.materials.table_slot * of.slots, Event::Material);
    }
}

/// The setters of a material's instances in flight, which can be inside
/// their function while another thread binds that material
/// (`gbuf_material_set_cb_param_q`, `gbuf_material_set_texture_index_q`,
/// `gbuf_material_rebuild_texture_indices_q`), by the material each was
/// passed, one entry per setter. A setter that replaces a stamped instance
/// stores the new handle before it fills the new instance
/// (set_texture_index: handle @0x144F66A7D, copy of the old table
/// @0x144F66A8E, the slot @0x144F66A2D; rebuild: handle @0x14249A909, the
/// table @0x14249A929; set_cb_param: handle @0x144F969E6, the block
/// @0x144F96A0A), and one that finds the instance unstamped writes it in
/// place; neither holds anything against a bind. A bind in between binds
/// and stamps the handle as it then stands, and the bytes the bind's detour
/// took are of an instance still being written. The card reads them when
/// the list that bound them executes, which can come before the setter's
/// own announcement at its return; on the console the card reads memory at
/// that moment, long after the setter is done. So a bind whose material has
/// a setter in flight ends only when that setter's announcement is queued
/// ([`setters_done`]): what was queued for the bind is then complete, the
/// setter's copy taken after the bind's and applied after it. The setters
/// take only the pool's free-list lock (`xmem_matcb_pool_free_deferred`,
/// held by it and the deferred-free tick for a few stores, never across a
/// wait) and the current thread's allocator, and their detours the feed's
/// lock (never held across a wait); none of them waits for a recording
/// thread, and none calls a bind, so a waiting bind cannot hold up what it
/// waits for. The other two writers of the pool are not among them: every
/// caller found of the instances' creation
/// (`gbuf_material_cb_instances_create_q`) and of the copy of a parameter
/// (`gbuf_material_copy_param_q`, which takes texture slot references
/// before it runs the texture-index setter, itself counted) passes a
/// material placed, cloned or made in the same call.
struct Setters {
    materials: Mutex<Vec<usize>>,
    done: Condvar,
}

static SETTERS: Setters = Setters { materials: Mutex::new(Vec::new()), done: Condvar::new() };

/// How many entries [`SETTERS`] holds: read by every bind with no lock, so
/// that binds take the lock only while some setter is in flight.
static SETTING: AtomicUsize = AtomicUsize::new(0);

/// A setter of the material's instances in flight on this thread, from
/// before its function to after its announcement.
struct Setting(usize);

impl Setting {
    /// Entered before the title's function: the count's increment is a
    /// locked instruction, so it is visible before any store or load of
    /// the function (the handle's store, the stamp's test).
    fn new(material: usize) -> Self {
        let mut materials = SETTERS.materials.lock().unwrap_or_else(PoisonError::into_inner);
        materials.push(material);
        SETTING.fetch_add(1, Ordering::SeqCst);
        Setting(material)
    }
}

impl Drop for Setting {
    /// Left after the setter's announcement is queued.
    fn drop(&mut self) {
        let mut materials = SETTERS.materials.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(i) = materials.iter().position(|&m| m == self.0) {
            materials.swap_remove(i);
        }
        SETTING.fetch_sub(1, Ordering::SeqCst);
        drop(materials);
        SETTERS.done.notify_all();
    }
}

/// At the end of a bind of `material`, with a setter in flight somewhere:
/// waits until no setter of `material` is (its announcement is queued).
fn setters_done(material: usize) {
    seen(BIND_WHILE_SETTING, 1);
    let mut materials = SETTERS.materials.lock().unwrap_or_else(PoisonError::into_inner);
    if !materials.contains(&material) {
        return;
    }
    seen(BIND_WAITED, 1);
    while materials.contains(&material) {
        materials = SETTERS.done.wait(materials).unwrap_or_else(PoisonError::into_inner);
    }
}

/// The instances of the material at `material`, as its writer left them.
fn material_written(material: usize, blocks: bool, table: bool) {
    let Some((t, _)) = TABLE.get() else {
        return;
    };
    // SAFETY: the material the title passed to the writer, alive at its
    // return; the handles read only when not 0.
    unsafe {
        let Some(of) = instances(t, material).filter(|of| of.handles != 0) else {
            return;
        };
        if heapfeed::heap_event_batch() && (blocks && of.blocks > 1 || (blocks && table && of.blocks > 0 && of.slots > 0)) {
            let mut batch = StackBatch::<16>::new(Event::Material);
            if blocks {
                let sizes: usize = load(of.shader + t.materials.block_sizes_at);
                if sizes != 0 {
                    for k in 0..of.blocks {
                        let size = usize::from(load::<u16>(sizes + size_of::<u16>() * k));
                        let ptr: usize = load(handle(t, &of, k));
                        if ptr != 0 && size != 0 {
                            batch.push(ptr, size);
                        }
                    }
                }
            }
            if table && of.slots != 0 {
                let ptr: usize = load(handle(t, &of, of.blocks));
                if ptr != 0 {
                    batch.push(ptr, t.materials.table_slot * of.slots);
                }
            }
            batch.flush();
            return;
        }
        if blocks {
            for k in 0..of.blocks {
                block_written(t, &of, k);
            }
        }
        if table {
            table_written(t, &of);
        }
    }
}

/// In place of `gbuf_material_cb_instances_create_q(material)`: the
/// function, then every block and the table.
extern "system" fn material_created(material: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize) -> u64 = unsafe { original(MATERIAL_CREATE) };
    if !heapfeed::on() {
        return original(material);
    }
    let result = original(material);
    material_written(material, true, true);
    result
}

/// In place of `gbuf_material_set_cb_param_q(material, param, source,
/// size)`: the function, then the parameter's block (its handle read after
/// the function, which may have replaced it); parameter 0 writes nothing.
/// A setter in flight ([`Setting`]) from before the function to after the
/// block.
extern "system" fn material_param_set(material: usize, param: usize, source: usize, size: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { original(MATERIAL_SET_PARAM) };
    if !heapfeed::on() {
        return original(material, param, source, size);
    }
    let _setting = Setting::new(material);
    let result = original(material, param, source, size);
    // A byte, in the low byte of its register.
    let param = param & 0xff;
    if param != 0
        && let Some((t, _)) = TABLE.get()
    {
        let m = &t.materials;
        // SAFETY: the material the title passed, alive at the return: its
        // shader's parameter table (read only when not 0) and the block it
        // names.
        unsafe {
            if let Some(of) = instances(t, material).filter(|of| of.handles != 0) {
                let params: usize = load(of.shader + m.params_at);
                if params != 0 {
                    let k = load::<u16>(params + m.param_stride * (param - 1) + m.param_block_at);
                    block_written(t, &of, usize::from(k));
                }
            }
        }
    }
    result
}

/// In place of `gbuf_material_copy_param_q(material, param, source, source
/// param)`: the function, then, for a constant parameter, its block, which
/// the function wrote whole in place whatever the instance's stamp.
extern "system" fn material_param_copied(material: usize, param: usize, source: usize, source_param: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { original(MATERIAL_COPY_PARAM) };
    if !heapfeed::on() {
        return original(material, param, source, source_param);
    }
    let result = original(material, param, source, source_param);
    // A byte, in the low byte of its register.
    let param = param & 0xff;
    if param != 0
        && let Some((t, _)) = TABLE.get()
    {
        let m = &t.materials;
        // SAFETY: the material the title passed, alive at the return: its
        // shader's parameter table (read only when not 0), the parameter's
        // kind and the block it names.
        unsafe {
            if let Some(of) = instances(t, material).filter(|of| of.handles != 0) {
                let params: usize = load(of.shader + m.params_at);
                if params != 0 {
                    let record = params + m.param_stride * (param - 1);
                    if load::<u8>(record + m.param_kind_at) == m.param_constant {
                        block_written(t, &of, usize::from(load::<u16>(record + m.param_block_at)));
                    }
                }
            }
        }
    }
    result
}

/// In place of `gbuf_material_set_texture_index_q(material, slot)`: the
/// function, then the table; its value passed back. A setter in flight
/// ([`Setting`]) from before the function to after the table.
extern "system" fn material_texture_set(material: usize, slot: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize) -> u64 = unsafe { original(MATERIAL_SET_TEXTURE) };
    if !heapfeed::on() {
        return original(material, slot);
    }
    let setting = Setting::new(material);
    let result = original(material, slot);
    material_written(material, false, true);
    drop(setting);
    result
}

/// In place of `gbuf_material_rebuild_texture_indices_q(material)`: the
/// function, then the table. A setter in flight ([`Setting`]) from before
/// the function to after the table.
extern "system" fn material_textures_rebuilt(material: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize) -> u64 = unsafe { original(MATERIAL_REBUILD_TEXTURES) };
    if !heapfeed::on() {
        return original(material);
    }
    let setting = Setting::new(material);
    let result = original(material);
    material_written(material, false, true);
    drop(setting);
    result
}

/// In place of `gbuf_material_bind_instances_q(material, ctx, descriptor)`:
/// each handle the descriptor names whose stamp is 0 (bound for the first
/// time since it was written; a later writer of a stamped handle replaces
/// it) is final; then the function, which reads the handles again, binds
/// and stamps them all; then, while a setter of the material is in flight,
/// the wait for its announcement ([`setters_done`]). The function's stamps
/// and the load of [`SETTING`] are kept in order by a full fence: a setter
/// that the load does not see had not entered when the stamps were stored,
/// so its stamp test finds them and it writes a new instance this bind did
/// not name; one that published a handle this bind read had entered before
/// (the title's stores and loads keep their order on x86-64, and the entry
/// is a locked instruction). Once per draw: a load per named handle when
/// there is nothing to copy, the fence, and a load of the count.
extern "system" fn material_binding(material: usize, ctx: usize, descriptor: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { original(MATERIAL_BIND) };
    if !heapfeed::on() || descriptor == 0 {
        return original(material, ctx, descriptor);
    }
    if let Some((t, _)) = TABLE.get() {
        let m = &t.materials;
        // SAFETY: the material and the descriptor the title passed, alive
        // for this call: the descriptor's bytes as the table lays them out,
        // the handles it names (which the function stamps).
        unsafe {
            if let Some(of) = instances(t, material).filter(|of| of.handles != 0) {
                let root: u8 = load(descriptor + m.bind_root_at);
                let view: u8 = load(descriptor + m.bind_view_at);
                if (root != m.no_root_constant || view != 0) && of.slots != 0 {
                    #[cfg(feature = "diagnostics")]
                    table_looked(xiaohu_hle::tableslots::BIND, material, &of);
                    if stamp(t, &of, of.blocks) == 0 {
                        table_written(t, &of);
                    }
                }
                let textures = usize::from(load::<u8>(descriptor + m.bind_textures_at));
                let blocks_at = descriptor + m.bind_textures_at + 1 + textures;
                let named = usize::from(load::<u8>(blocks_at));
                for j in 0..named {
                    let k = usize::from(load::<u8>(blocks_at + 1 + j));
                    if k < of.blocks && stamp(t, &of, k) == 0 {
                        block_written(t, &of, k);
                    }
                }
            }
        }
    }
    let result = original(material, ctx, descriptor);
    fence(Ordering::SeqCst);
    if SETTING.load(Ordering::Relaxed) != 0 {
        setters_done(material);
    }
    result
}

/// Diagnostics: the title names the texture-index table of `material` for
/// the card at `place`; its slots as they stand are counted by what each
/// names (`xiaohu_gpu` `tableslots`).
///
/// # Safety
/// `of` was read by [`instances`] of `material` with handles.
#[cfg(feature = "diagnostics")]
unsafe fn table_looked(place: usize, material: usize, of: &Instances) {
    let Some((t, image)) = TABLE.get() else {
        return;
    };
    if of.slots == 0 {
        return;
    }
    // SAFETY: by the contract: with slots the table's handle is H[n], and
    // its instance holds that many slots; the title's global.
    unsafe {
        let ptr: usize = load(handle(t, of, of.blocks));
        if ptr == 0 {
            return;
        }
        let base: u64 = global(image + t.materials.view_index_base);
        let mut slots = [0u32; 256];
        for (i, slot) in slots[..of.slots].iter_mut().enumerate() {
            *slot = load(ptr + t.materials.table_slot * i);
        }
        xiaohu_hle::tableslots::table(place, material, ptr, base, &slots[..of.slots]);
    }
}

/// Diagnostics, in place of the hit records' builder `sub_144EE0570`: the
/// function, then the material's table when the record names it.
#[cfg(feature = "diagnostics")]
extern "system" fn hit_record_built(geometry: usize, record: usize, a3: usize, a4: usize, a5: usize, a6: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize, usize, usize, usize) -> u64 = unsafe { original(HIT_RECORD) };
    let result = original(geometry, record, a3, a4, a5, a6);
    if let Some((t, _)) = TABLE.get()
        && geometry != 0
        && record != 0
    {
        // SAFETY: the geometry and the record the title passed, alive for
        // this call; the material at the geometry's +0, as the function
        // read it.
        unsafe {
            if load::<u32>(record + t.hit_table_at) != 0 {
                let material: usize = load(geometry);
                if let Some(of) = instances(t, material).filter(|of| of.handles != 0) {
                    table_looked(xiaohu_hle::tableslots::HIT, material, &of);
                }
            }
        }
    }
    result
}

// The reserved index names an unchanged record. The allocator wrote to
// scratch instead, so feeding that index would report a fictitious write.
fn record_address(r: &RecordPool, result: u64, none: u32, records: usize, stride: usize, bytes: usize) -> Option<usize> {
    let index = result & r.index_mask;
    if index == u64::from(none) & r.index_mask || records == 0 || stride < r.record {
        return None;
    }
    let offset = (index as usize).checked_mul(stride)?;
    if offset.checked_add(r.record)? > bytes {
        return None;
    }
    let address = records.checked_add(offset)?;
    address.checked_add(r.record)?;
    Some(address)
}

/// In place of `gpupool_record48_rebuild_q(set)`: whether it writes a
/// record is read at entry; then the function, and the record it wrote, by
/// the index it returns (passed back).
extern "system" fn record_rebuilt(set: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize) -> u64 = unsafe { original(RECORD_REBUILD) };
    if !heapfeed::on() {
        return original(set);
    }
    let Some((t, image)) = TABLE.get() else {
        return original(set);
    };
    let r = &t.record_pool;
    // SAFETY: the set the title passed, alive for this call.
    let writes = set != 0 && unsafe { load::<i64>(set + r.rebuild_at) } < 0;
    let result = original(set);
    if writes {
        // SAFETY: the layout size and reserved index are fixed before
        // rebuilds start. The descriptor, when present, supplies base and stride.
        unsafe {
            let pool: usize = global(image + r.pool);
            if pool != 0 {
                let records: usize = load(pool + r.records_at);
                let stride = load::<u32>(pool + r.stride_at) as usize;
                let bytes = global::<u32>(image + r.bytes) as usize;
                let none = global::<u32>(image + r.none);
                if let Some(address) = record_address(r, result, none, records, stride, bytes) {
                    heapfeed::written(address, r.record, Event::RecordPool);
                }
            }
        }
    }
    result
}

/// In place of `drawpacket_build(item, model, a, b, e)` (the fifth on the
/// stack, passed on there): the function, then the item's 92-byte draw
/// record, which it writes on every path after its write-backs.
extern "system" fn drawpacket_built(item: usize, model: usize, a: u64, b: u64, e: u64) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, u64, u64, u64) -> u64 = unsafe { original(DRAWPACKET_BUILD) };
    if !heapfeed::on() {
        return original(item, model, a, b, e);
    }
    let guard = DrawPacketGuard::enter();
    let result = original(item, model, a, b, e);
    if item != 0
        && let Some((t, _)) = TABLE.get()
    {
        // SAFETY: the item the title passed; its caller uses it after the
        // call, so it is alive at the return.
        let record: usize = unsafe { load(item + t.draw_record_at) };
        if guard.0 {
            guard.push_and_finish(record, t.draw_record);
            return result;
        }
        if record != 0 {
            heapfeed::written(record, t.draw_record, Event::WriteBack);
        }
    }
    drop(guard);
    result
}

/// The drawpacket item of `entity` for `view` with sub-item 0, as the
/// title's `pass_entity_view_item_find(entity, view, 0)` finds it; 0 if it
/// has none.
///
/// # Safety
/// `entity` is an entity the title's list for the view names, alive while
/// the view's finish job runs, laid out as `t` says.
unsafe fn view_item(t: &HeapEvents, entity: usize, view: u32) -> usize {
    let v = &t.view_items;
    // SAFETY: by the contract: the entity's count of items and their
    // addresses, each item's key read only when the address is not 0.
    unsafe {
        let count = (load::<u32>(entity + v.item_count_at) as usize).min(v.items_most);
        for i in 0..count {
            let item: usize = load(entity + v.items_at + size_of::<u64>() * i);
            if item == 0 {
                continue;
            }
            let key: u32 = load(item + v.item_key_at);
            if key >> v.view_shift == view && (key >> v.sub_shift) & v.sub_mask == 0 {
                return item;
            }
        }
    }
    0
}

/// The key of `object` in the frame's instance map as the finish job forms
/// it, with the pool index `pool` (the object's own, or another for the
/// test below); `None` when the pool has no descriptor (the job would fault
/// there, it does not turn).
///
/// # Safety
/// `object` is 0 or an object the view's list names, laid out as `v` says,
/// in an image at `image`.
unsafe fn instance_key(v: &ViewItems, image: usize, object: usize, pool: usize) -> Option<u32> {
    if object == 0 {
        return Some(0x1FFFF);
    }
    // SAFETY: by the contract: the pools' table is the title's, each
    // descriptor's fields read only when it is not 0.
    unsafe {
        let descriptor: usize = global(image + v.pools + size_of::<u64>() * (pool & 0x1F));
        if descriptor == 0 {
            return None;
        }
        let base: usize = load(descriptor);
        let stride = load::<u32>(descriptor + v.pool_stride_at) as usize;
        let generations: usize = load(descriptor + v.pool_generations_at);
        if stride == 0 || generations == 0 || object < base {
            return None;
        }
        let index = ((object - base) / stride) as u32 & 0x1FFFF;
        let generation: u32 = load(generations + size_of::<u32>() * index as usize);
        Some(index | (pool as u32 & 0x1F) << 17 | (generation << 5) & 0xFFC0_0000)
    }
}

/// Whether the frame's instance map holds `key`, probed as its inserter
/// probes it (a group with an empty control byte ends the search).
///
/// # Safety
/// The map's globals are the title's, as `v` says, in an image at `image`.
unsafe fn map_holds(v: &ViewItems, image: usize, key: u32) -> bool {
    // SAFETY: by the contract: the map's count and groups, each group read
    // only inside the count.
    unsafe {
        let groups_n = global::<u32>(image + v.map);
        let groups: usize = global(image + v.map + size_of::<u64>());
        if groups_n == 0 || groups == 0 || !groups_n.is_power_of_two() {
            return false;
        }
        let mut h = key ^ key >> 16;
        h = h.wrapping_mul(0x85EB_CA6B);
        h ^= h >> 13;
        h = h.wrapping_mul(0xC2B2_AE35);
        h ^= h >> 16;
        let tag = (h & 0x7F) as u8;
        let mut group = (h >> 7) & (groups_n - 1);
        for _ in 0..groups_n {
            let at = groups + v.map_group * group as usize;
            let mut empty = false;
            for i in 0..16 {
                let control: u8 = load(at + i);
                if control == tag && load::<u32>(at + 16 + 8 * i) == key {
                    return true;
                }
                empty |= control == 0x80;
            }
            if empty {
                return false;
            }
            group = (group + 1) & (groups_n - 1);
        }
        false
    }
}

/// How often the finish job was spared an object its map does not hold.
static UNHELD: AtomicU64 = AtomicU64::new(0);

/// Calls the finish job `original` for `vis`, but first asks the frame's
/// instance map for every object of the view's list as the job will: the
/// job's own probe has no end, so one object the map does not hold keeps it
/// turning and the frame never begins (the stall reporter's "no frame
/// begun", then the title's watchdog). Such entries are left out of the
/// list the job reads (a list of our own, the title's put back at the
/// return), so their objects are not drawn in this view this frame, and
/// each case is told with what the map and the object say. Costs a hash
/// probe per entry; the list is untouched when every object is held.
///
/// # Safety
/// `vis` is the view the title passed to its finish job, at the job's entry.
unsafe fn without_unheld(vis: usize, original: extern "system" fn(usize) -> u64) -> u64 {
    let Some(&(ref t, image)) = TABLE.get() else {
        return original(vis);
    };
    let v = &t.view_items;
    if vis == 0 || v.map == 0 {
        return original(vis);
    }
    // SAFETY: the view the title passed and its list, which only its job
    // reads while it runs; each entry, object and entity as the job reads
    // them; the list's globals written back before the return.
    unsafe {
        let view = load::<i32>(vis + v.view_at);
        if view < 0 {
            return original(vis);
        }
        let list = image + v.lists + v.list_stride * view as usize;
        let count = global::<u32>(list + v.count_at) as usize;
        let entries: usize = global(list + v.entries_at);
        if entries == 0 || count == 0 || count > WALK_GUARD {
            return original(vis);
        }
        let unheld = |i: usize| -> Option<(usize, u32, usize)> {
            let entry = entries + v.entry * i;
            let entity: usize = load(entry + v.entry_entity_at);
            if entity != 0 && load::<u8>(entity + v.skip_at) & v.skip_bit != 0 {
                return None;
            }
            let object: usize = load(entry + v.entry_object_at);
            let pool = if object == 0 { 0 } else { load::<u8>(object + v.pool_at) as usize };
            let key = instance_key(v, image, object, pool)?;
            (!map_holds(v, image, key)).then_some((object, key, pool))
        };
        let Some(first) = (0..count).find(|&i| unheld(i).is_some()) else {
            return original(vis);
        };
        // Eight-byte words, as aligned as the title's entries.
        let words = v.entry / size_of::<u64>();
        let mut kept: Vec<u64> = Vec::with_capacity(count * words);
        let mut left = 0;
        for i in 0..count {
            let entry = entries + v.entry * i;
            if i >= first
                && let Some((object, key, pool)) = unheld(i)
            {
                left += 1;
                let n = UNHELD.fetch_add(1, Ordering::Relaxed);
                if n < 32 || n.is_power_of_two() {
                    let entity: usize = load(entry + v.entry_entity_at);
                    // The test of the bulk inserter, which takes the pool's
                    // index from a 4-bit field: does the map hold the object
                    // under the index's low four bits?
                    let low = instance_key(v, image, object, pool & 0xF).is_some_and(|k| map_holds(v, image, k));
                    tracing::warn!(
                        "view finish: the frame's instance map does not hold the object of entry {i} of view \
                         {view}'s {count} (object {object:#x}, pool {pool}, key {key:#010x}, entity \
                         {entity:#x}, has an item: {}); held under pool {}: {low}; map {} groups, {} entries; \
                         left out so the finish job does not turn for ever (case {})",
                        view_item(t, entity, view as u32) != 0,
                        pool & 0xF,
                        global::<u32>(image + v.map),
                        global::<u32>(image + v.map + 4),
                        n + 1,
                    );
                }
                continue;
            }
            kept.extend_from_slice(std::slice::from_raw_parts(entry as *const u64, words));
        }
        let entries_at = (list + v.entries_at) as *mut usize;
        let count_at = (list + v.count_at) as *mut u32;
        entries_at.write_volatile(kept.as_ptr() as usize);
        count_at.write_volatile((count - left) as u32);
        let result = original(vis);
        entries_at.write_volatile(entries);
        count_at.write_volatile(count as u32);
        result
    }
}

/// In place of `frameheap_view_finish_fill_items(vis)`: the function, then
/// the per-LOD instance lists of the items it filled, final now: the items
/// of the view's CPU-path entities, each list whole (as many entries as the
/// item's draw record says; the function fills a part).
extern "system" fn view_finished(vis: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize) -> u64 = unsafe { original(VIEW_FINISH) };
    // SAFETY: the view the title passed, at the entry of its finish job.
    let result = unsafe { without_unheld(vis, original) };
    if !heapfeed::on() {
        return result;
    }
    let Some((t, image)) = TABLE.get() else {
        return result;
    };
    if vis == 0 {
        return result;
    }
    let v = &t.view_items;
    // SAFETY: the view the title passed, alive at the return (its finish
    // job goes on with it); the view's list of CPU-path instances, which the
    // function has just walked and no other thread changes while the view's
    // job runs; each entity and item as the function read them.
    unsafe {
        let view = load::<i32>(vis + v.view_at);
        if view < 0 {
            return result;
        }
        let list = image + v.lists + v.list_stride * view as usize;
        let count = global::<u32>(list + v.count_at) as usize;
        let entries: usize = global(list + v.entries_at);
        if entries == 0 {
            return result;
        }
        // Consecutive entries of one entity are the rule: its item is told
        // once.
        let batch_on = heapfeed::heap_event_batch();
        let mut batch = StackBatch::<32>::new(Event::InstanceLists);
        let (mut last, mut told) = (0, 0);
        for i in 0..count.min(WALK_GUARD) {
            let entity: usize = load(entries + v.entry * i + v.entry_entity_at);
            if entity == 0 || entity == last || load::<u8>(entity + v.skip_at) & v.skip_bit != 0 {
                continue;
            }
            last = entity;
            let item = view_item(t, entity, view as u32);
            if item == 0 || item == told {
                continue;
            }
            told = item;
            let record: usize = load(item + t.draw_record_at);
            if record == 0 {
                continue;
            }
            let bytes = load::<u32>(record + v.record_count_at) as usize * v.list_entry;
            if bytes == 0 {
                continue;
            }
            for lod in 0..v.lods {
                let lod_list: usize = load(item + v.lod_lists_at + size_of::<u64>() * lod);
                if lod_list != 0 {
                    if batch_on {
                        batch.push(lod_list, bytes);
                    } else {
                        heapfeed::written(lod_list, bytes, Event::InstanceLists);
                    }
                }
            }
        }
        batch.flush();
        if count > WALK_GUARD {
            seen(WALK_STOPPED, 1);
        }
    }
    result
}

/// Detours the title's statements that a range of its graphics heap is
/// written, in the image at `base`, if it is a build we have them for, and
/// tells the feed when all are in (`xiaohu_gpu::heapfeed::hooked`):
/// without all of them the heap is not fed (its buffers have host copies
/// of their own). Call before the title runs.
pub fn heap_events(blake3_hex: &str, base: usize) {
    let Some(events) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.heap_events) else {
        tracing::warn!("hook: none for this build (heap events); the graphics heap is not fed");
        return;
    };
    let _ = TABLE.set((events, base));
    let fh = &events.frame_heaps;
    let wb_count = fh.written_back.len().min(WRITEBACK_BASE_ADDRS.len());
    for (i, &heap) in fh.written_back.iter().take(wb_count).enumerate() {
        WRITEBACK_BASE_ADDRS[i].store(base + fh.base + size_of::<u64>() * heap, Ordering::Relaxed);
    }
    WRITEBACK_BASE_COUNT.store(wb_count, Ordering::Release);
    // Options are fixed for the process. Select the specialized handler once
    // so a writeback need not check cached flags on each call.
    let fast_unbatched =
        heapfeed::specialize_writeback_hook() && heap_events_fast() && !drawpacket_batch_on();
    let skip_clwb = skip_title_clwb();
    let writeback: extern "system" fn(usize, usize) -> u64 = match (fast_unbatched, skip_clwb) {
        (true, false) => written_back::<true, false>,
        (false, false) => written_back::<false, false>,
        (true, true) => written_back::<true, true>,
        (false, true) => written_back::<false, true>,
    };
    let e = &events;
    // The enqueues and the discard first, which take what the kicks note
    // and mark; the flip before the write-back, whose marks it takes. Until
    // the feed is told the hooks are in, each placed hook only calls the
    // function.
    let detours: [(&str, &Function, usize, usize); 17] = [
        ("frame_gpuqueue_enqueue_lists", &e.enqueue_lists, enqueueing_lists as *const () as usize, ENQUEUE_LISTS),
        ("frame_gpuqueue_enqueue_batch", &e.enqueue_batch, enqueueing_batch as *const () as usize, ENQUEUE_BATCH),
        (
            "frame_gpuqueue_discard_batch_items_q",
            &e.discard_batch,
            discarding as *const () as usize,
            DISCARD_BATCH,
        ),
        ("gctx_kick_q", &e.kick, kicking as *const () as usize, KICK),
        ("gctx_end_phase_submit", &e.end_phase_submit, phase_submitting as *const () as usize, END_PHASE_SUBMIT),
        ("cctx_kick_async_q", &e.kick_async, kicking_async as *const () as usize, KICK_ASYNC),
        ("frameheap_flip", &e.flip, flipping as *const () as usize, FLIP),
        ("xmem_cache_writeback_range", &e.writeback, writeback as *const () as usize, WRITEBACK),
        ("gbuf_material_cb_instances_create_q", &e.material_create, material_created as *const () as usize, MATERIAL_CREATE),
        ("gbuf_material_set_cb_param_q", &e.material_set_param, material_param_set as *const () as usize, MATERIAL_SET_PARAM),
        (
            "gbuf_material_copy_param_q",
            &e.material_copy_param,
            material_param_copied as *const () as usize,
            MATERIAL_COPY_PARAM,
        ),
        (
            "gbuf_material_set_texture_index_q",
            &e.material_set_texture,
            material_texture_set as *const () as usize,
            MATERIAL_SET_TEXTURE,
        ),
        (
            "gbuf_material_rebuild_texture_indices_q",
            &e.material_rebuild_textures,
            material_textures_rebuilt as *const () as usize,
            MATERIAL_REBUILD_TEXTURES,
        ),
        ("gbuf_material_bind_instances_q", &e.material_bind, material_binding as *const () as usize, MATERIAL_BIND),
        ("gpupool_record48_rebuild_q", &e.record_rebuild, record_rebuilt as *const () as usize, RECORD_REBUILD),
        ("drawpacket_build", &e.drawpacket_build, drawpacket_built as *const () as usize, DRAWPACKET_BUILD),
        ("frameheap_view_finish_fill_items", &e.view_finish, view_finished as *const () as usize, VIEW_FINISH),
    ];
    for (name, f, hook, row) in detours {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, &ORIGINALS[row]) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (heap events)", f.rva),
            Err(e) => {
                tracing::warn!(
                    "hook: {name} at title+{:#x} not placed: {e}; the hooks after it are not placed and the \
                     graphics heap is not fed (heap events)",
                    f.rva
                );
                return;
            }
        }
    }
    // Diagnostics: the hit records' builder, for the slots their material
    // tables name (`xiaohu_gpu` `tableslots`). Nothing rests on it.
    #[cfg(feature = "diagnostics")]
    {
        let f = &e.hit_record;
        // SAFETY: as above.
        match unsafe {
            xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, hit_record_built as *const () as usize, &ORIGINALS[HIT_RECORD])
        } {
            Ok(()) => tracing::debug!("hook: the hit records' builder at title+{:#x} (material tables' slots)", f.rva),
            Err(e) => tracing::debug!("hook: the hit records' builder at title+{:#x} not placed: {e}", f.rva),
        }
    }
    // Said now, not at the first kick.
    let _ = compute_way();
    heapfeed::hooked();
    if skip_clwb {
        tracing::info!(
            "hook: xmem_cache_writeback_range: skipping title clwb loop while graphics heap is fed (XIAOHU_SKIP_TITLE_CLWB)"
        );
    }
    tracing::debug!("hook: heap events: all 17 hooks in; the title's statements that a range of the graphics heap is written are heard");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writeback_return_value_matches_x64_lea_wrapping() {
        assert_eq!(writeback_return_value(0x2_4000_0000, 0x1000), 0x2_4000_0fff);
        assert_eq!(writeback_return_value(0x2_4000_003f, 2), 0x2_4000_0040);
        assert_eq!(writeback_return_value(0x2_4000_0040, 0), 0x2_4000_003f);
        assert_eq!(writeback_return_value(0, 0), u64::MAX);
        assert_eq!(writeback_return_value(usize::MAX, 2), 0);
    }

    #[test]
    fn drawpacket_batch_buffers_and_flushes_on_nested_and_overflow() {
        // Exercise DP_BATCH nesting and overflow without touching global HOOKED state.
        DP_BATCH.with(|cell| {
            let mut b = cell.borrow_mut();
            b.depth = 1;
            b.len = 0;
        });
        assert!(dp_batch_push(0x1000, 64));
        assert!(dp_batch_push(0x1040, 92));
        DP_BATCH.with(|cell| {
            let b = cell.borrow();
            assert_eq!(b.len, 2);
            assert_eq!(b.entries[0], (0x1000, 64));
            assert_eq!(b.entries[1], (0x1040, 92));
        });
        // Overflow past DP_BATCH_CAP flushes and retains the latest entry.
        for i in 0..DP_BATCH_CAP {
            assert!(dp_batch_push(0x2000 + i * 64, 64));
        }
        DP_BATCH.with(|cell| {
            let b = cell.borrow();
            assert!(b.len > 0 && b.len <= DP_BATCH_CAP);
        });
        // Dropping guard at depth 1 resets depth to 0 and drains remaining entries.
        let guard = DrawPacketGuard(true);
        drop(guard);
        DP_BATCH.with(|cell| {
            let b = cell.borrow();
            assert_eq!(b.depth, 0);
            assert_eq!(b.len, 0);
        });
        // Outside drawpacket_built, dp_batch_push returns false.
        assert!(!dp_batch_push(0x3000, 64));
    }

    #[test]
    fn stack_batch_handles_empty_and_overflow() {
        let mut b = StackBatch::<4>::new(Event::InstanceLists);
        b.push(0x1000, 0);
        assert_eq!(b.len, 0);
        for i in 0..6 {
            b.push(0x1000 + i * 16, 16);
        }
        assert_eq!(b.len, 2);
        b.flush();
        assert_eq!(b.len, 0);
    }

    #[test]
    fn cpug_last_kept_flat_matches_btree_and_microbench() {
        use std::hint::black_box;
        use std::time::Instant;

        let mut flat = LastKeptFlat::new();
        let mut tree = BTreeMap::new();
        // Verify exact equivalence across inline and spill ranges + removals.
        for i in 1..=24usize {
            let k = 0x1000_0000 + i * 0x100;
            let v1 = (0x2000_0000 + i * 0x10000, 0x2000_0000 + i * 0x10000 + 128);
            assert_eq!(flat.insert(k, v1), tree.insert(k, v1));
        }
        for i in 1..=24usize {
            let k = 0x1000_0000 + i * 0x100;
            let v2 = (0x3000_0000 + i * 0x10000, 0x3000_0000 + i * 0x10000 + 256);
            assert_eq!(flat.insert(k, v2), tree.insert(k, v2));
        }
        for i in (1..=24usize).step_by(3) {
            let k = 0x1000_0000 + i * 0x100;
            assert_eq!(flat.remove(k), tree.remove(&k));
            assert_eq!(flat.remove(k), tree.remove(&k));
        }

        // Microbenchmark: 8-context steady-state update (matches game's 8 recording contexts).
        let mut flat8 = LastKeptFlat::new();
        let mut tree8 = BTreeMap::new();
        let keys: [usize; 8] = std::array::from_fn(|i| 0x4000_0000 + i * 0x280);
        for &k in &keys {
            flat8.insert(k, (k, k + 64));
            tree8.insert(k, (k, k + 64));
        }
        let iters = 200_000usize;
        let t0 = Instant::now();
        for i in 0..iters {
            let k = keys[i & 7];
            black_box(tree8.insert(black_box(k), (k, k + (i & 0xfff))));
        }
        let tree_ns = t0.elapsed().as_nanos() as f64 / iters as f64;

        let t1 = Instant::now();
        for i in 0..iters {
            let k = keys[i & 7];
            black_box(flat8.insert(black_box(k), (k, k + (i & 0xfff))));
        }
        let flat_ns = t1.elapsed().as_nanos() as f64 / iters as f64;
        eprintln!(
            "bench_cpug_last_kept: btree={tree_ns:.2} ns/call -> flat8={flat_ns:.2} ns/call ({:.2}x)",
            tree_ns / flat_ns.max(0.01)
        );
    }
}

/// The compute contexts' pages against a small model of the title's: a pool,
/// its page records, contexts, batches of one entry each, laid out as the
/// build's table says. The card's copy starts as an earlier life left it and
/// takes only what is told.
#[cfg(test)]
mod compute_pages_tests {
    use super::*;
    use std::sync::MutexGuard;

    const PAGE: usize = 0x1000;
    const PAGES: usize = 8;
    /// What the earlier life left on the card.
    const STALE: u8 = 0xEE;
    const NEW: ComputeWay = ComputeWay { send: true, stale: None };
    const OLD: ComputeWay = ComputeWay { send: false, stale: None };

    fn put<T>(at: usize, value: T) {
        // SAFETY: a place in the model's own memory.
        unsafe { (at as *mut T).write_unaligned(value) }
    }

    fn get<T: Copy>(at: usize) -> T {
        // SAFETY: as above.
        unsafe { load(at) }
    }

    /// Zeroed memory for the test program's life.
    fn memory(bytes: usize) -> usize {
        Box::leak(vec![0u64; bytes.div_ceil(8)].into_boxed_slice()).as_mut_ptr() as usize
    }

    struct Title {
        table: HeapEvents,
        image: usize,
        pool: usize,
        records: usize,
        card: Vec<u8>,
        told: told::Heard,
    }

    #[derive(Clone, Copy)]
    struct Context {
        cmdbuf: usize,
        batch: usize,
        entry: usize,
    }

    /// The pool behind [`MARKS`] is made once, so the tests take turns.
    fn title() -> (MutexGuard<'static, ()>, Title) {
        static TURN: Mutex<()> = Mutex::new(());
        static MADE: OnceLock<(usize, usize, usize)> = OnceLock::new();
        let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        let mut table = xiaohu_game::hooks::hooks(xiaohu_game::KNOWN_BUILDS[0].blake3).unwrap().heap_events.unwrap();
        (table.transient.pool_base, table.transient.pool_size) = (0, 8);
        (table.transient.page_count, table.transient.page_size) = (16, 20);
        let &(image, pool, records) = MADE.get_or_init(|| {
            let (image, pool) = (memory(32), memory(PAGE * PAGES));
            put(image, pool);
            put(image + 8, PAGE * PAGES);
            put(image + 16, PAGES as u32);
            put(image + 20, PAGE as u32);
            (image, pool, memory(PAGES * 0x58))
        });
        let marks = MARKS.pool(&table, image).unwrap();
        assert_eq!((marks.base, marks.page, marks.marks.len()), (pool, PAGE, PAGES));
        for i in 0..PAGES {
            marks.marks[i].store(0, Ordering::Release);
            put(records + i * 0x58, [0u8; 0x58]);
            put(records + i * 0x58 + table.transient.page_memory_at, pool + i * PAGE);
        }
        (turn, Title { table, image, pool, records, card: vec![STALE; PAGE * PAGES], told: Vec::new() })
    }

    impl Title {
        fn record(&self, page: usize) -> usize {
            self.records + page * 0x58
        }

        /// What `f` tells the feed goes to the card.
        fn hear(&mut self, f: impl FnOnce(&HeapEvents, usize)) {
            let (table, image) = (self.table, self.image);
            for (event, at, bytes) in told::listen(|| f(&table, image)) {
                self.card[at - self.pool..][..bytes.len()].copy_from_slice(&bytes);
                self.told.push((event, at, bytes));
            }
        }

        fn context(&self) -> Context {
            let mut c = Context { cmdbuf: memory(0xA0), batch: 0, entry: 0 };
            self.open(&mut c);
            c
        }

        /// A new batch with one entry.
        fn open(&self, c: &mut Context) {
            (c.batch, c.entry) = (memory(0x80), memory(0x80));
            put(c.batch + self.table.transient.batch_entries_at, c.entry);
        }

        fn chain(&self, head: usize, next_at: usize, record: usize) {
            let mut at = head;
            while get::<usize>(at) != 0 {
                at = get::<usize>(at) + next_at;
            }
            put(at, record);
            put(record + next_at, 0usize);
        }

        /// The context's page is `page` from here on (`transient_alloc_new_page`).
        fn turn_page(&self, c: &Context, page: usize) {
            let tp = &self.table.transient;
            let (before, record) = (get::<usize>(c.cmdbuf + tp.page_at), self.record(page));
            assert_eq!(get::<u32>(record + tp.page_refs_at), 0);
            put(record + tp.page_refs_at, 1u32);
            self.chain(c.entry + tp.entry_taken_at, tp.page_next_taken_at, record);
            put(c.cmdbuf + tp.page_at, record);
            put(c.cmdbuf + tp.cursor_at, self.pool + (page + 1) * PAGE);
            put(c.cmdbuf + tp.left_at, PAGE as u32);
            if before != 0 {
                self.unbind(c, (before - self.records) / 0x58);
            }
        }

        /// Constants written in the current page and bound; their address.
        fn bind(&self, c: &Context, byte: u8, len: usize) -> usize {
            let tp = &self.table.transient;
            let at = get::<usize>(c.cmdbuf + tp.cursor_at) - len;
            put(c.cmdbuf + tp.cursor_at, at);
            put(c.cmdbuf + tp.left_at, get::<u32>(c.cmdbuf + tp.left_at) - len as u32);
            for i in 0..len {
                put(at + i, byte);
            }
            let refs = get::<usize>(c.cmdbuf + tp.page_at) + tp.page_refs_at;
            put(refs, get::<u32>(refs) + 1);
            at
        }

        /// One reference to `page` less; the last puts it on the freed chain.
        fn unbind(&self, c: &Context, page: usize) {
            let tp = &self.table.transient;
            let refs = self.record(page) + tp.page_refs_at;
            put(refs, get::<u32>(refs) - 1);
            if get::<u32>(refs) == 0 {
                self.chain(c.entry + tp.entry_freed_at, tp.page_next_at, self.record(page));
            }
        }

        /// The kick: told, trimmed, and the batch handed on.
        fn kick(&mut self, c: &mut Context, way: ComputeWay) -> usize {
            let cmdbuf = c.cmdbuf;
            // SAFETY: the model's context, laid out as its table says.
            self.hear(|t, image| unsafe {
                compute_kicked(t, image, cmdbuf, way);
            });
            let batch = c.batch;
            self.open(c);
            batch
        }

        fn enqueue(&mut self, batch: usize, way: ComputeWay) {
            // SAFETY: the model's batch, laid out as its table says.
            self.hear(|t, image| unsafe { compute_enqueued(t, image, batch, way) });
        }

        fn on_card(&self, at: usize, len: usize) -> &[u8] {
            &self.card[at - self.pool..][..len]
        }
    }

    fn counted() -> [u64; 4] {
        std::array::from_fn(|i| COMPUTE[TAKEN_PAGES + i].load(Ordering::Relaxed))
    }

    fn since(before: [u64; 4]) -> [u64; 4] {
        let now = counted();
        std::array::from_fn(|i| now[i] - before[i])
    }

    #[test]
    fn a_page_the_context_filled_and_still_holds_goes_up_with_the_batch() {
        for (way, right) in [(OLD, false), (NEW, true)] {
            let (_turn, mut title) = title();
            let mut c = title.context();
            title.turn_page(&c, 0);
            let first = title.bind(&c, 0x11, 64);
            title.turn_page(&c, 1);
            let second = title.bind(&c, 0x22, 64);
            let before = counted();
            let batch = title.kick(&mut c, way);
            title.enqueue(batch, way);
            assert_eq!(title.on_card(second, 64), [0x22; 64], "the kept page, both ways");
            assert_eq!(title.on_card(first, 64), if right { [0x11; 64] } else { [STALE; 64] });
            assert_eq!(since(before), [1, PAGE as u64, 0, 0], "counted both ways");
        }
    }

    #[test]
    fn a_page_kept_at_the_kick_before_and_left_since_goes_up_with_the_batch() {
        for (way, right) in [(OLD, false), (NEW, true)] {
            let (_turn, mut title) = title();
            let mut c = title.context();
            title.turn_page(&c, 0);
            let first = title.bind(&c, 0x11, 64);
            let batch = title.kick(&mut c, way);
            title.enqueue(batch, way);
            assert_eq!(title.on_card(first, 64), [0x11; 64]);
            // Below the cursor of that kick, then on to the next page.
            let second = title.bind(&c, 0x22, 128);
            title.turn_page(&c, 1);
            let third = title.bind(&c, 0x33, 64);
            let before = counted();
            let batch = title.kick(&mut c, way);
            // Before the batch is handed on, whichever thread enqueues it.
            assert_eq!(title.on_card(second, 128), if right { [0x22; 128] } else { [STALE; 128] });
            title.enqueue(batch, way);
            assert_eq!(title.on_card(third, 64), [0x33; 64]);
            assert_eq!(title.on_card(second, 128), if right { [0x22; 128] } else { [STALE; 128] });
            assert_eq!(since(before), [0, 0, 1, (first - title.pool) as u64]);
        }
    }

    #[test]
    fn pages_freed_with_the_batch_go_up_once_and_are_not_counted() {
        for way in [OLD, NEW] {
            let (_turn, mut title) = title();
            let mut c = title.context();
            title.turn_page(&c, 0);
            title.bind(&c, 0x11, 64);
            let batch = title.kick(&mut c, way);
            title.enqueue(batch, way);
            let second = title.bind(&c, 0x22, 64);
            // Page 1 is taken and freed for this batch, page 0 was kept.
            title.turn_page(&c, 1);
            let third = title.bind(&c, 0x33, 64);
            title.turn_page(&c, 2);
            for page in [0, 0, 1] {
                title.unbind(&c, page);
            }
            let (before, told) = (counted(), title.told.len());
            let batch = title.kick(&mut c, way);
            title.enqueue(batch, way);
            assert_eq!(title.on_card(second, 64), [0x22; 64]);
            assert_eq!(title.on_card(third, 64), [0x33; 64]);
            assert_eq!(since(before), [0; 4]);
            let releases = title.told[told..].iter().filter(|t| t.1 < title.pool + 2 * PAGE);
            assert_eq!(releases.map(|t| t.0).collect::<Vec<_>>(), [Event::TransientRelease; 2]);
            let pool = MARKS.pool(&title.table, title.image).unwrap();
            assert_eq!(pool.marks[0].load(Ordering::Relaxed), 0, "forgotten at the release");
        }
    }

    #[test]
    fn what_the_context_writes_in_its_kept_page_waits_for_the_batch_that_reads_it() {
        let (_turn, mut title) = title();
        let mut c = title.context();
        title.turn_page(&c, 0);
        let first = title.bind(&c, 0x11, 64);
        let batch = title.kick(&mut c, NEW);
        // The context records on; only then another thread enqueues.
        let second = title.bind(&c, 0x22, 64);
        let told = title.told.len();
        title.enqueue(batch, NEW);
        assert_eq!(title.told.len(), told, "nothing of the page the context writes in");
        assert_eq!(title.on_card(first, 64), [0x11; 64]);
        assert_eq!(title.on_card(second, 64), [STALE; 64]);
        let batch = title.kick(&mut c, NEW);
        assert_eq!(title.on_card(second, 64), [0x22; 64]);
        title.enqueue(batch, NEW);
        // The close: all let go of, the rest goes up below the last cursor.
        let third = title.bind(&c, 0x33, 64);
        for _ in 0..4 {
            title.unbind(&c, 0);
        }
        title.enqueue(c.batch, NEW);
        assert_eq!(title.on_card(third, 64), [0x33; 64]);
        assert_eq!(title.told.last().map(|t| (t.0, t.1, t.2.len())), Some((Event::TransientRelease, title.pool, second - title.pool)));
    }

    #[test]
    fn a_page_in_its_next_life_is_not_taken_for_the_one_left() {
        let (_turn, mut title) = title();
        let mut c = title.context();
        title.turn_page(&c, 0);
        title.bind(&c, 0x11, 64);
        let batch = title.kick(&mut c, NEW);
        title.enqueue(batch, NEW);
        // The close, and the same context again; another holds page 0 now.
        title.unbind(&c, 0);
        title.unbind(&c, 0);
        title.enqueue(c.batch, NEW);
        title.open(&mut c);
        put(c.cmdbuf + title.table.transient.page_at, 0usize);
        let other = title.context();
        title.turn_page(&other, 0);
        title.bind(&other, 0x44, 256);
        title.turn_page(&c, 1);
        title.bind(&c, 0x22, 64);
        let (before, told) = (counted(), title.told.len());
        let batch = title.kick(&mut c, NEW);
        title.enqueue(batch, NEW);
        assert_eq!(since(before), [0; 4]);
        assert!(title.told[told..].iter().all(|t| t.1 >= title.pool + PAGE), "nothing of the other's page");
    }

    #[test]
    fn stale_word_is_read() {
        assert_eq!(parse_stale(None), None);
        for off in ["", "0", "on", "0x", "0x1_0", "0x100000000"] {
            assert_eq!(parse_stale(Some(off)), None, "{off:?}");
        }
        assert_eq!(parse_stale(Some(" 1 ")), Some(0x400));
        assert_eq!(parse_stale(Some("0x7fffffff")), Some(0x7fff_ffff));
    }
}
