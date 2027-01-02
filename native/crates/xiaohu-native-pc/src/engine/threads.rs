//! More recording threads than the title's build has: eight, or what
//! `XIAOHU_NATIVE_SUBRENDER_WORKERS` asks (6 to 8; 5 leaves the title as it is).
//!
//! The title records its parallel render phases on five threads, a count
//! compiled into it: its per-thread data are static arrays of five (by the
//! index byte in the thread's TLS block) or six (by index + flag, the
//! render thread first), addressed from some four thousand instructions,
//! and a setter called off those threads changes all six elements with
//! code written out six times. What is done about each, before the title
//! runs (the arrays first, the count last):
//!
//! 1. Every such array is moved to memory near the image with room behind
//!    it, and every instruction that addresses it is aimed there
//!    (`xiaohu_native_loader::move_data`, which finds them itself and refuses on
//!    a count the build's table does not give). The first elements stay as
//!    they are laid out, so the title's code for its own five is unchanged.
//! 2. An added thread gets an index byte the build never used
//!    (`xiaohu_native_game::subrender`, `added`), so its elements lie in that
//!    room, and the title's indexed code serves it as written.
//! 3. The setters that change "all six" are detoured to a thunk that runs
//!    each again for every added element (`xiaohu_native_loader`, `replay`), from
//!    the first start of the recording threads on.
//! 4. What the title counts or encodes by thread: the count itself, the
//!    index byte a thread is given, the waiter's tag in a task's budget
//!    word (the thread's number, so it stays in four bits), the ranks that
//!    have a page reservation, and the mask of slots its contexts take in
//!    the textures' state records (a byte: eight threads at most). A record
//!    has two pointers for each of five such slots; an added thread's are
//!    kept here, by the record's address (`track_cell`).
//! 5. Arrays inside objects (the particle manager's, the async queue's
//!    events, the render-phase objects' viewports): the object is made
//!    longer and the added elements lie behind its end, or the array is
//!    used at its end. Where the title builds or rewrites an array element
//!    by element, with code written out for five, the added elements are
//!    done right after its last (`xiaohu_native_loader::call_after`): the same
//!    call, or a copy of the last element where the title makes them alike.
//!
//! Async compute is turned off by the title's own switch: each recording
//! thread would have a second context for it, and the title has twelve
//! track slots for all its contexts (the render thread's and five threads'
//! two each are eleven). [`super::threads_async`] gives it more, where that is wanted; then it stays on.
//!
//! After the arrays are moved, a step that fails leaves the title's count
//! at five: the moved arrays alone change nothing it does.

use std::cell::Cell;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::sync::{OnceLock, RwLock};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};

use xiaohu_native_game::subrender::{Act, By, Fill, Subrender, Table};

/// The build's recording threads, and the elements it has by slot.
const BUILT: usize = 5;

struct Live {
    table: &'static Subrender,
    base: usize,
    /// Where each of the table's arrays is now.
    homes: Vec<usize>,
    /// The index bytes of the threads added.
    added: &'static [u8],
}

static LIVE: OnceLock<Live> = OnceLock::new();
static ONE_QUEUE: AtomicBool = AtomicBool::new(false);

/// Whether the title runs on one queue (async compute patched off).
pub(crate) fn one_queue() -> bool {
    ONE_QUEUE.load(Ordering::Relaxed)
}

/// The element of an added thread (its number among the added ones, its
/// index byte) in an array addressed by `by`.
fn element(by: By, k: usize, index: u8) -> usize {
    match by {
        By::Slot => index as usize + 1,
        By::Worker => index as usize,
        By::Thread | By::Rank => BUILT + k,
    }
}

/// The elements the build has in an array, and the elements it gets.
fn elements(by: By, highest: u8) -> (usize, usize) {
    match by {
        By::Slot => (BUILT + 1, highest as usize + 2),
        By::Worker => (BUILT, highest as usize + 1),
        By::Thread | By::Rank => (BUILT, 16),
    }
}

/// The bytes a moved array gets: every row where it is, and the last one
/// as long as the highest element needs.
fn room(t: &Table, highest: u8) -> usize {
    let (built, all) = elements(t.by, highest);
    t.len - built * t.stride + all * t.stride
}

impl Live {
    /// Calls `each` with the address of every added thread's element in
    /// every row of array `i`, and of the build's last element in that row.
    fn added_elements(&self, i: usize, mut each: impl FnMut(usize, usize)) {
        let t = &self.table.tables[i];
        let (built, _) = elements(t.by, 0);
        for &row in t.rows {
            let first = self.homes[i] + row;
            for (k, &index) in self.added.iter().enumerate() {
                each(first + element(t.by, k, index) * t.stride, first + (built - 1) * t.stride);
            }
        }
    }
}

const SHARDS: usize = 64;
const TRACK_CACHE_LEN: usize = 256;
const VIEW_CACHE_LEN: usize = 64;

#[derive(Default)]
struct RecordHasher(u64);

impl Hasher for RecordHasher {
    fn finish(&self) -> u64 {
        self.0 ^ (self.0 >> 32)
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_usize(byte as usize);
        }
    }

    fn write_usize(&mut self, word: usize) {
        self.0 = (self.0.rotate_left(5) ^ word as u64).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

type RecordMap<K, V> = HashMap<K, V, BuildHasherDefault<RecordHasher>>;

#[repr(align(64))]
struct Shard<K, V>(RwLock<Option<RecordMap<K, V>>>);

impl<K: Copy + Eq + Hash, V: Copy> Shard<K, V> {
    const EMPTY: Self = Self(RwLock::new(None));

    fn get(&self, key: K) -> Option<V> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(&key).copied()
    }

    #[cold]
    fn get_or_make(&self, key: K, make: impl FnOnce() -> V) -> V {
        if let Some(value) = self.get(key) {
            return value;
        }
        let mut map = self.0.write().unwrap_or_else(|e| e.into_inner());
        *map.get_or_insert_with(Default::default).entry(key).or_insert_with(make)
    }
}

fn cache_slot(hash: u64, len: usize) -> usize {
    // Take high bits so regularly spaced records don't all hit one slot.
    (hash.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (64 - len.ilog2())) as usize
}

type TrackCells = [AtomicU64; 6];
type ViewKey = (usize, usize, usize);

thread_local! {
    static TRACK_CACHE: [Cell<(usize, Option<&'static TrackCells>)>; TRACK_CACHE_LEN] =
        const { [const { Cell::new((0, None)) }; TRACK_CACHE_LEN] };
    static VIEW_CACHE: [Cell<(ViewKey, usize)>; VIEW_CACHE_LEN] =
        const { [const { Cell::new(((0, 0, 0), 0)) }; VIEW_CACHE_LEN] };
}

/// The pointers a texture's state record would hold for the queue slots
/// behind the build's five (two for each: `first_use_rec`, `worker_xrec`),
/// by the record's address. A record's cells are never taken away: the
/// title clears a record it allocates, and so are they then.
static TRACK: [Shard<usize, &'static TrackCells>; SHARDS] = [const { Shard::EMPTY }; SHARDS];

/// Lock-free open-addressed cache of state-record cells (`XIAOHU_NATIVE_PC_DRAW_FAST=0`: not):
/// a recording thread visits more records per frame than `TRACK_CACHE` holds, and even an
/// `RwLock::read` writes to a shared cache line contended by all recording threads.
struct Found {
    entry: AtomicUsize,
    cells: AtomicPtr<TrackCells>,
}

const FOUND: usize = 1 << 14;
/// Probe length before falling back to `TRACK`.
const FOUND_TRIES: usize = 8;

static TRACK_FOUND: [Found; FOUND] =
    [const { Found { entry: AtomicUsize::new(0), cells: AtomicPtr::new(std::ptr::null_mut()) } }; FOUND];

fn found_places(entry: usize) -> impl Iterator<Item = &'static Found> {
    let first = cache_slot((entry >> 4) as u64, FOUND);
    (0..FOUND_TRIES).map(move |k| &TRACK_FOUND[(first + k) % FOUND])
}

fn found(entry: usize) -> Option<&'static TrackCells> {
    for place in found_places(entry) {
        match place.entry.load(Ordering::Acquire) {
            0 => return None,
            // SAFETY: null (concurrent insert) or leaked `'static` cells.
            e if e == entry => return unsafe { place.cells.load(Ordering::Acquire).as_ref() },
            _ => {}
        }
    }
    None
}

fn find_again(entry: usize, cells: &'static TrackCells) {
    // (0 is a place nobody has.)
    if entry == 0 {
        return;
    }
    for place in found_places(entry) {
        // (Looked at first: also an exchange that fails takes the line away from every other thread, and where all places are taken they would do that at each miss.)
        match place.entry.load(Ordering::Relaxed) {
            0 => {}
            e if e == entry => return,
            _ => continue,
        }
        match place.entry.compare_exchange(0, entry, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return place.cells.store(std::ptr::from_ref(cells).cast_mut(), Ordering::Release),
            Err(e) if e == entry => return,
            Err(_) => {}
        }
    }
}

/// Where record `entry` keeps pointer `kind` (0, 1) of queue slot `slot`
/// (5 to 7).
extern "C" fn track_cell(entry: usize, slot: usize, kind: usize) -> *const AtomicU64 {
    let at = ((slot - BUILT) * 2 + kind).min(5);
    let fast = crate::render::fast::draw_fast();
    let cells = TRACK_CACHE.with(|cache| {
        let cached = &cache[cache_slot((entry >> 4) as u64, TRACK_CACHE_LEN)];
        let (key, cells) = cached.get();
        if key == entry && let Some(cells) = cells {
            return cells;
        }
        let cells = if fast {
            found(entry).unwrap_or_else(|| {
                let cells: &'static TrackCells = TRACK[(entry >> 6) & (SHARDS - 1)]
                    .get_or_make(entry, || Box::leak(Box::new([const { AtomicU64::new(0) }; 6])));
                find_again(entry, cells);
                cells
            })
        } else {
            TRACK[(entry >> 6) & (SHARDS - 1)]
                .get_or_make(entry, || Box::leak(Box::new([const { AtomicU64::new(0) }; 6])))
        };
        cached.set((entry, Some(cells)));
        cells
    });
    &cells[at]
}

/// After the title cleared a record it just allocated (`entry`).
fn track_made(entry: usize, _: usize) {
    let hit = if crate::render::fast::draw_fast() { found(entry) } else { None };
    if let Some(cells) = hit.or_else(|| TRACK[(entry >> 6) & (SHARDS - 1)].get(entry)) {
        for cell in cells {
            cell.store(0, Ordering::Relaxed);
        }
    }
}

/// A view as the title keeps it (`rage_tex_view`): the texture at +8, the
/// range of its last transition at +0x12, its descriptor at +0x18.
#[repr(C, align(16))]
struct View([u8; 32]);

/// An added thread's views of the shadow maps' depth targets, by the row,
/// the thread and the target.
static SHADOW_VIEWS: [Shard<ViewKey, usize>; SHARDS] = [const { Shard::EMPTY }; SHARDS];

/// The view of target `index` of the row at `row` for the thread whose
/// index byte is `scaled / 16`. The title's five views of a target differ
/// in nothing but the range each thread writes before it uses its own
/// (they have one descriptor), and a use begins and ends within one call
/// on one thread: an added thread's is a copy of the first thread's, taken
/// again at every use so that it follows the title's making the views anew.
extern "C" fn shadow_view(row: usize, scaled: usize, index: usize) -> usize {
    let key = (row, scaled >> 4, index);
    let view = VIEW_CACHE.with(|cache| {
        let mut hash = RecordHasher::default();
        hash.write_usize(row >> 3);
        hash.write_usize(key.1);
        hash.write_usize(index);
        let cached = &cache[cache_slot(hash.finish(), VIEW_CACHE_LEN)];
        let (known, view) = cached.get();
        if known == key && view != 0 {
            return view;
        }
        let shard = (hash.finish() >> 48) as usize & (SHARDS - 1);
        let view = SHADOW_VIEWS[shard].get_or_make(key, || Box::into_raw(Box::new(View([0; 32]))) as usize);
        cached.set((key, view));
        view
    });
    unsafe {
        let first = *((*(row as *const usize) + index * 8) as *const usize);
        std::ptr::copy_nonoverlapping(first as *const u8, view as *mut u8, 32);
    }
    view
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lockless_found_table_serves_every_record_across_threads() {
        let entry = |n: usize| 0x7_0000_0000 + n * 0x40;
        let lookup = move || {
            (0..FOUND + 5000)
                .map(|n| {
                    let e = entry(n);
                    let cells = found(e).unwrap_or_else(|| {
                        let cells: &'static TrackCells = TRACK[(e >> 6) & (SHARDS - 1)]
                            .get_or_make(e, || Box::leak(Box::new([const { AtomicU64::new(0) }; 6])));
                        find_again(e, cells);
                        cells
                    });
                    std::ptr::from_ref(cells) as usize
                })
                .collect::<Vec<_>>()
        };
        let all: Vec<Vec<usize>> = (0..4)
            .map(|_| std::thread::spawn(lookup))
            .collect::<Vec<_>>()
            .into_iter()
            .map(|t| t.join().unwrap())
            .collect();
        assert!(all.windows(2).all(|w| w[0] == w[1]));
        assert_eq!(all[0].iter().collect::<std::collections::HashSet<_>>().len(), FOUND + 5000);
        assert_eq!(lookup(), all[0]);
    }

    #[test]
    fn clearing_reused_record_preserves_cached_cells() {
        let entry = 0x1234_5680;
        let cells: [&AtomicU64; 6] = std::array::from_fn(|n| {
            // SAFETY: track_cell returns a cell in the record's leaked allocation.
            unsafe { &*track_cell(entry, BUILT + n / 2, n % 2) }
        });
        for cell in cells {
            cell.store(17, Ordering::Relaxed);
        }
        std::thread::spawn(move || track_made(entry, 0)).join().unwrap();
        for (n, cell) in cells.into_iter().enumerate() {
            assert_eq!(cell.load(Ordering::Relaxed), 0);
            assert_eq!(std::ptr::from_ref(cell), track_cell(entry, BUILT + n / 2, n % 2));
        }
    }

    #[test]
    fn cached_shadow_view_is_copied_again_for_each_use() {
        let original = [1u8; 32];
        let replacement = [2u8; 32];
        let mut targets = [original.as_ptr() as usize];
        let target = targets.as_mut_ptr();
        let row = target as usize;
        let row = std::ptr::from_ref(&row) as usize;

        let view = shadow_view(row, BUILT * 16, 0);
        // SAFETY: shadow_view returns a live 32-byte view, read here by its owner.
        assert_eq!(unsafe { (view as *const [u8; 32]).read() }, original);
        // SAFETY: target points to the first slot of targets above.
        unsafe { target.write(replacement.as_ptr() as usize) };
        assert_eq!(shadow_view(row, BUILT * 16, 0), view);
        // SAFETY: the same view was refreshed by shadow_view.
        assert_eq!(unsafe { (view as *const [u8; 32]).read() }, replacement);
        assert_ne!(shadow_view(row, (BUILT + 1) * 16, 0), view);
    }

    #[test]
    fn default_recording_workers_scale_without_oversubscribing_six_core_cpus() {
        // <= 12T (4C/8T, 6C/12T, 6P+8E bound) -> 6 recording threads; 16T+ -> 8.
        assert_eq!(default_workers(8, 8), Some(6));
        assert_eq!(default_workers(8, 12), Some(6));
        assert_eq!(default_workers(8, 14), Some(7));
        assert_eq!(default_workers(8, 16), Some(8));
        assert_eq!(default_workers(8, 32), Some(8));
        assert_eq!(default_workers(5, 16), None);

        // Explicit XIAOHU_NATIVE_SUBRENDER_WORKERS always overrides the default scaling.
        assert_eq!(resolve_workers(Some("8"), 8, 12), Some(8));
        assert_eq!(resolve_workers(Some("7"), 8, 12), Some(7));
        assert_eq!(resolve_workers(Some("5"), 8, 16), None);
        assert_eq!(resolve_workers(Some("4"), 8, 16), None);
        assert_eq!(resolve_workers(Some("12"), 8, 12), Some(8));
        assert_eq!(resolve_workers(Some("bad"), 8, 12), Some(6));
        assert_eq!(resolve_workers(None, 8, 12), Some(6));
    }

    #[test]
    fn recording_workers_by_fast_cores_avoid_hybrid_e_core_spill() {
        // Stays >= BUILT + 1 (6) on <=4 fast cores so title async-compute stays off unless 5 is asked.
        assert_eq!(default_workers_by_fast(8, 8, 4), Some(6));
        assert_eq!(default_workers_by_fast(8, 16, 4), Some(6));
        // SMT-off 8C/8T (or affinity 0x5555): capped by logical/2 so 8 logical threads are not oversubscribed.
        assert_eq!(default_workers_by_fast(8, 8, 8), Some(6));
        // 6C/12T, 6P+4E (16T, 6P), 6P+8E (20T, 6P), 6P/6T+8E (14T, 6P): all 6 instead of spilling onto E-cores.
        assert_eq!(default_workers_by_fast(8, 12, 6), Some(6));
        assert_eq!(default_workers_by_fast(8, 16, 6), Some(6));
        assert_eq!(default_workers_by_fast(8, 20, 6), Some(6));
        assert_eq!(default_workers_by_fast(8, 14, 6), Some(6));
        // 8C/16T and 8P/8T+12E (20T, 8P): stay at 8.
        assert_eq!(default_workers_by_fast(8, 16, 8), Some(8));
        assert_eq!(default_workers_by_fast(8, 20, 8), Some(8));
        assert_eq!(default_workers_by_fast(5, 16, 8), None);
        // Explicit override still wins; invalid values fall back to fast-core cap.
        assert_eq!(resolve_workers_with(None, 8, 16, Some(6)), Some(6));
        assert_eq!(resolve_workers_with(None, 8, 8, Some(4)), Some(6));
        assert_eq!(resolve_workers_with(Some("5"), 8, 16, Some(6)), None);
        assert_eq!(resolve_workers_with(Some("7"), 8, 16, Some(6)), Some(7));
        assert_eq!(resolve_workers_with(Some("bad"), 8, 16, Some(6)), Some(6));
    }

    #[test]
    fn four_thread_mode_keeps_titles_five_recorders_without_async_compute() {
        assert!(!keep_built_on_four(None, 4, false, false));
        assert!(keep_built_on_four(None, 4, true, false));
        assert!(keep_built_on_four(None, 2, true, false));
        // More than 4 usable threads, explicit worker override, or requested async compute keep existing behavior.
        assert!(!keep_built_on_four(None, 5, true, false));
        assert!(!keep_built_on_four(None, 6, true, false));
        assert!(!keep_built_on_four(None, 8, true, false));
        assert!(!keep_built_on_four(Some("6"), 4, true, false));
        assert!(!keep_built_on_four(None, 4, true, true));
    }

    #[test]
    fn five_recorders_switch_keeps_titles_five_without_async_compute_up_to_eight_threads() {
        // Off by default on every thread count.
        for n in [2, 4, 6, 8, 12, 16] {
            assert_eq!(keep_built_without_async(None, n, false, false, false), None);
        }
        // Opt-in switch covers 4-, 6-, and 8-thread CPUs, and leaves >8-thread CPUs untouched.
        for n in [2, 4, 5, 6, 7, 8] {
            assert_eq!(keep_built_without_async(None, n, false, true, false), Some("XIAOHU_NATIVE_FIVE_RECORDERS=1"));
        }
        for n in [9, 12, 16] {
            assert_eq!(keep_built_without_async(None, n, false, true, false), None);
        }
        // Existing four-thread switch keeps its label on <=4; five-recorders covers 5..=8.
        assert_eq!(keep_built_without_async(None, 4, true, true, false), Some("XIAOHU_NATIVE_FOUR_THREAD_WORKERS=1"));
        assert_eq!(keep_built_without_async(None, 6, true, true, false), Some("XIAOHU_NATIVE_FIVE_RECORDERS=1"));
        assert_eq!(keep_built_without_async(None, 8, true, true, false), Some("XIAOHU_NATIVE_FIVE_RECORDERS=1"));
        // Explicit worker count or requested async compute still wins.
        assert_eq!(keep_built_without_async(Some("6"), 8, false, true, false), None);
        assert_eq!(keep_built_without_async(Some("5"), 6, false, true, false), None);
        assert_eq!(keep_built_without_async(None, 6, false, true, true), None);
    }
}

unsafe extern "C" {
    fn xiaohu_native_shadow_view_r12();
    fn xiaohu_native_shadow_view_r15();
    fn xiaohu_native_track_load_first();
    fn xiaohu_native_track_store_first();
    fn xiaohu_native_track_clear_second();
    fn xiaohu_native_track_load_second();
    fn xiaohu_native_track_store_second();
    fn xiaohu_native_track_clear_first();
}

// One routine for each of the six instructions (`track_slots`), called in
// its place: the instruction itself for a slot below five, else the same
// on the cell `track_cell` gives. `NOTICE#02_track_cell` takes the record,
// the slot and the kind on the stack, returns the cell in rax and keeps
// every other register and the flags; the two that clear keep the flags
// themselves, the others stand before a `test` or a `cmp`.
//
// The vector registers are kept whole: these routines stand in the middle of
// the engine's code, which may hold 256 bits there, and Rust built for this
// processor clears the upper halves of all sixteen (`vzeroupper`).
std::arch::global_asm!(
    "
    .globl xiaohu_native_track_cell
xiaohu_native_track_cell:
    pushfq
    push rbp
    mov rbp, rsp
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    lea rsp, [rsp - 0x240]
    and rsp, -32
    vmovups [rsp + 0x20], ymm0
    vmovups [rsp + 0x40], ymm1
    vmovups [rsp + 0x60], ymm2
    vmovups [rsp + 0x80], ymm3
    vmovups [rsp + 0xa0], ymm4
    vmovups [rsp + 0xc0], ymm5
    vmovups [rsp + 0xe0], ymm6
    vmovups [rsp + 0x100], ymm7
    vmovups [rsp + 0x120], ymm8
    vmovups [rsp + 0x140], ymm9
    vmovups [rsp + 0x160], ymm10
    vmovups [rsp + 0x180], ymm11
    vmovups [rsp + 0x1a0], ymm12
    vmovups [rsp + 0x1c0], ymm13
    vmovups [rsp + 0x1e0], ymm14
    vmovups [rsp + 0x200], ymm15
    mov rcx, [rbp + 40]
    mov rdx, [rbp + 32]
    mov r8, [rbp + 24]
    call {cell}
    vmovups ymm0, [rsp + 0x20]
    vmovups ymm1, [rsp + 0x40]
    vmovups ymm2, [rsp + 0x60]
    vmovups ymm3, [rsp + 0x80]
    vmovups ymm4, [rsp + 0xa0]
    vmovups ymm5, [rsp + 0xc0]
    vmovups ymm6, [rsp + 0xe0]
    vmovups ymm7, [rsp + 0x100]
    vmovups ymm8, [rsp + 0x120]
    vmovups ymm9, [rsp + 0x140]
    vmovups ymm10, [rsp + 0x160]
    vmovups ymm11, [rsp + 0x180]
    vmovups ymm12, [rsp + 0x1a0]
    vmovups ymm13, [rsp + 0x1c0]
    vmovups ymm14, [rsp + 0x1e0]
    vmovups ymm15, [rsp + 0x200]
    lea rsp, [rbp - 48]
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rbp
    popfq
    ret

    .globl xiaohu_native_shadow_view
xiaohu_native_shadow_view:
    pushfq
    push rbp
    mov rbp, rsp
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    lea rsp, [rsp - 0x240]
    and rsp, -32
    vmovups [rsp + 0x20], ymm0
    vmovups [rsp + 0x40], ymm1
    vmovups [rsp + 0x60], ymm2
    vmovups [rsp + 0x80], ymm3
    vmovups [rsp + 0xa0], ymm4
    vmovups [rsp + 0xc0], ymm5
    vmovups [rsp + 0xe0], ymm6
    vmovups [rsp + 0x100], ymm7
    vmovups [rsp + 0x120], ymm8
    vmovups [rsp + 0x140], ymm9
    vmovups [rsp + 0x160], ymm10
    vmovups [rsp + 0x180], ymm11
    vmovups [rsp + 0x1a0], ymm12
    vmovups [rsp + 0x1c0], ymm13
    vmovups [rsp + 0x1e0], ymm14
    vmovups [rsp + 0x200], ymm15
    mov rcx, [rbp + 40]
    mov rdx, [rbp + 32]
    mov r8, [rbp + 24]
    call {view}
    vmovups ymm0, [rsp + 0x20]
    vmovups ymm1, [rsp + 0x40]
    vmovups ymm2, [rsp + 0x60]
    vmovups ymm3, [rsp + 0x80]
    vmovups ymm4, [rsp + 0xa0]
    vmovups ymm5, [rsp + 0xc0]
    vmovups ymm6, [rsp + 0xe0]
    vmovups ymm7, [rsp + 0x100]
    vmovups ymm8, [rsp + 0x120]
    vmovups ymm9, [rsp + 0x140]
    vmovups ymm10, [rsp + 0x160]
    vmovups ymm11, [rsp + 0x180]
    vmovups ymm12, [rsp + 0x1a0]
    vmovups ymm13, [rsp + 0x1c0]
    vmovups ymm14, [rsp + 0x1e0]
    vmovups ymm15, [rsp + 0x200]
    lea rsp, [rbp - 48]
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rbp
    popfq
    ret

    .globl xiaohu_native_shadow_view_r12
xiaohu_native_shadow_view_r12:
    pushfq
    cmp eax, 80
    jae 1f
    mov rax, [rax + rdx]
    mov r12, [rax + rcx*8]
    popfq
    ret
1:  push rdx
    push rax
    push rcx
    call xiaohu_native_shadow_view
    lea rsp, [rsp + 24]
    mov r12, rax
    popfq
    ret

    .globl xiaohu_native_shadow_view_r15
xiaohu_native_shadow_view_r15:
    pushfq
    cmp eax, 80
    jae 1f
    mov rax, [rax + rdx]
    mov r15, [rax + rcx*8]
    popfq
    ret
1:  push rdx
    push rax
    push rcx
    call xiaohu_native_shadow_view
    lea rsp, [rsp + 24]
    mov r15, rax
    popfq
    ret

    .globl xiaohu_native_track_load_first
xiaohu_native_track_load_first:
    cmp edi, 5
    jae 1f
    mov r12, [r13 + rdi*8]
    ret
1:  push rax
    push r13
    push rdi
    push 0
    call xiaohu_native_track_cell
    lea rsp, [rsp + 24]
    mov r12, [rax]
    pop rax
    ret

    .globl xiaohu_native_track_store_first
xiaohu_native_track_store_first:
    cmp edi, 5
    jae 1f
    mov [r13 + rdi*8], r12
    ret
1:  push rax
    push r13
    push rdi
    push 0
    call xiaohu_native_track_cell
    lea rsp, [rsp + 24]
    mov [rax], r12
    pop rax
    ret

    .globl xiaohu_native_track_clear_second
xiaohu_native_track_clear_second:
    pushfq
    cmp edi, 5
    jae 1f
    mov qword ptr [r13 + rdi*8 + 0x28], 0
    popfq
    ret
1:  push rax
    push r13
    push rdi
    push 1
    call xiaohu_native_track_cell
    lea rsp, [rsp + 24]
    mov qword ptr [rax], 0
    pop rax
    popfq
    ret

    .globl xiaohu_native_track_load_second
xiaohu_native_track_load_second:
    cmp r12d, 5
    jae 1f
    mov rbx, [r14 + r12*8 + 0x28]
    ret
1:  push rax
    push r14
    push r12
    push 1
    call xiaohu_native_track_cell
    lea rsp, [rsp + 24]
    mov rbx, [rax]
    pop rax
    ret

    .globl xiaohu_native_track_store_second
xiaohu_native_track_store_second:
    cmp r12d, 5
    jae 1f
    mov [r14 + r12*8 + 0x28], rbx
    ret
1:  push rax
    push r14
    push r12
    push 1
    call xiaohu_native_track_cell
    lea rsp, [rsp + 24]
    mov [rax], rbx
    pop rax
    ret

    .globl xiaohu_native_track_clear_first
xiaohu_native_track_clear_first:
    pushfq
    cmp r12d, 5
    jae 1f
    mov qword ptr [r14 + r12*8], 0
    popfq
    ret
1:  push rax
    push r14
    push r12
    push 0
    call xiaohu_native_track_cell
    lea rsp, [rsp + 24]
    mov qword ptr [rax], 0
    pop rax
    popfq
    ret
    ",
    cell = sym track_cell,
    view = sym shadow_view,
);

/// `frame_run_render_phases` as it was.
static RUN_PHASES: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_run_render_phases(list)`, whose first call makes the
/// recording threads: before that call, the added threads' elements of the
/// arrays marked so become copies of the build's last one (which no thread
/// has had for its own yet), their wait semaphores are made, and the
/// setters start to run for them too.
extern "system" fn run_phases(list: usize, b: usize, c: usize, d: usize) -> u64 {
    static FIRST: std::sync::Once = std::sync::Once::new();
    FIRST.call_once(|| {
        let Some(live) = LIVE.get() else { return };
        let s = live.table;
        for (i, t) in s.tables.iter().enumerate() {
            if t.fill == Fill::Copy {
                // SAFETY: elements of an array of ours, `stride` long each;
                // no thread has an added element's index yet.
                live.added_elements(i, |element, last| unsafe {
                    std::ptr::copy_nonoverlapping(last as *const u8, element as *mut u8, t.stride);
                    for &at in t.fix {
                        let pointer = (element + at) as *mut usize;
                        if let Some(inside) = pointer.read().checked_sub(last).filter(|&inside| inside < t.stride) {
                            pointer.write(element + inside);
                        }
                    }
                });
            }
        }
        // SAFETY: the title's own maker of these semaphores, on its render
        // thread; the table of handles is ours, 16 long.
        let create: extern "system" fn(u32) -> usize = unsafe { std::mem::transmute(live.base + s.semaphore_create) };
        live.added_elements(s.wait_semaphores, |element, _| unsafe { (element as *mut usize).write(create(0)) });
        xiaohu_native_loader::replay_for(live.added);
    });
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(RUN_PHASES.load(Ordering::Acquire)) };
    original(list, b, c, d)
}

/// The function of `reset` as it was.
static RESET: AtomicUsize = AtomicUsize::new(0);

/// In place of the function that sets every element of an array to -1: the
/// function, then the same for the added threads' elements.
extern "system" fn reset(a: usize, b: usize, c: usize, d: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(RESET.load(Ordering::Acquire)) };
    let result = original(a, b, c, d);
    if let Some(live) = LIVE.get() {
        let i = live.table.reset.1;
        let stride = live.table.tables[i].stride;
        // SAFETY: elements of an array of ours.
        live.added_elements(i, |element, _| unsafe { std::ptr::write_bytes(element as *mut u8, 0xFF, stride) });
    }
    result
}

/// After call `k` of `built`, whose rcx was `first`: the same for each
/// added thread's element, which lies as far behind the build's last as
/// its index says.
fn built(first: usize, k: usize) {
    let Some(live) = LIVE.get() else { return };
    let built = &live.table.built[k];
    let (count, _) = elements(built.by, 0);
    let rel = i32::from_le_bytes([built.call.bytes[1], built.call.bytes[2], built.call.bytes[3], built.call.bytes[4]]);
    let callee = (live.base + built.call.rva + 5).wrapping_add_signed(rel as isize);
    for &row in built.rows {
        let last = first.wrapping_add_signed(row);
        for (k, &index) in live.added.iter().enumerate() {
            let added = match built.into {
                Some(table) => live.homes[table] + element(built.by, k, index) * built.stride,
                None => last + (element(built.by, k, index) - (count - 1)) * built.stride,
            };
            // SAFETY: an element of an array of ours, or of an object the
            // title allocated as long as `grown` says; the function is the
            // one the title's call names, which takes the element only.
            unsafe {
                match built.act {
                    Act::Call => {
                        let call: extern "system" fn(usize) -> usize = std::mem::transmute(callee);
                        call(added);
                    }
                    Act::Copy => std::ptr::copy_nonoverlapping(last as *const u8, added as *mut u8, built.stride),
                }
            }
        }
    }
}

/// The functions that make and that refresh the slots' viewports, as they
/// were.
static VIEWPORTS_CREATE: AtomicUsize = AtomicUsize::new(0);
static VIEWPORTS_REFRESH: AtomicUsize = AtomicUsize::new(0);

/// The added threads' viewports of the table of seven: allocated if the
/// build's last is and they are not, and its bytes.
fn slot_viewports() {
    let Some(live) = LIVE.get() else { return };
    let v = &live.table.slot_viewports;
    let table = live.homes[v.table] as *mut usize;
    // SAFETY: the table of ours, as long as the highest index needs; the
    // title's allocator, on a thread of the title's.
    unsafe {
        let last = table.add(BUILT + 1).read();
        if last == 0 {
            return;
        }
        let allocate: extern "system" fn(usize) -> usize = std::mem::transmute(live.base + v.allocate);
        for &index in live.added {
            // A thread's slot, and the one after it.
            for entry in [index as usize + 1, index as usize + 2] {
                let mut viewport = table.add(entry).read();
                if viewport == 0 {
                    viewport = allocate(v.size);
                    if viewport == 0 {
                        continue;
                    }
                }
                std::ptr::copy_nonoverlapping(last as *const u8, viewport as *mut u8, v.size);
                table.add(entry).write(viewport);
            }
        }
    }
}

extern "system" fn viewports_create(a: usize, b: usize, c: usize, d: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(VIEWPORTS_CREATE.load(Ordering::Acquire)) };
    let result = original(a, b, c, d);
    slot_viewports();
    result
}

extern "system" fn viewports_refresh(a: usize, b: usize, c: usize, d: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(VIEWPORTS_REFRESH.load(Ordering::Acquire)) };
    let result = original(a, b, c, d);
    slot_viewports();
    result
}

/// The particle manager's three arrays at its end: (offset, bytes, fill).
fn particle_arrays(s: &Subrender) -> ([(usize, usize, u8); 3], usize) {
    let all = *s.added.iter().max().unwrap_or(&0) as usize + 1;
    let mut at = s.particles.size;
    let arrays = s.particles.arrays.map(|(_, stride, fill)| {
        let array = (at, all * stride, fill);
        at += (all * stride).next_multiple_of(8);
        array
    });
    (arrays, at.next_multiple_of(16))
}

/// The particle manager's constructor as it was.
static PARTICLES: AtomicUsize = AtomicUsize::new(0);

/// In place of the particle manager's constructor: the constructor, then
/// the arrays at the object's end filled as it fills the build's.
extern "system" fn particles(this: usize, b: usize, c: usize, d: usize) -> usize {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> usize = unsafe { std::mem::transmute(PARTICLES.load(Ordering::Acquire)) };
    let result = original(this, b, c, d);
    if let Some(live) = LIVE.get() {
        for (at, bytes, fill) in particle_arrays(live.table).0 {
            // SAFETY: the object is allocated as long as these arrays need.
            unsafe { std::ptr::write_bytes((this + at) as *mut u8, fill, bytes) };
        }
    }
    result
}

/// The async queue's length with an event for every slot.
fn async_queue_size(s: &Subrender) -> usize {
    (s.async_queue.events_at + (*s.added.iter().max().unwrap_or(&0) as usize + 2) * 8).next_multiple_of(16)
}

/// In place of the call of the async queue's constructor: the call, then
/// an event for every slot behind the build's six.
extern "system" fn async_queue(this: usize, b: usize, c: usize, d: usize) -> usize {
    let Some(live) = LIVE.get() else { return 0 };
    let q = &live.table.async_queue;
    let rel = i32::from_le_bytes([q.construct.bytes[1], q.construct.bytes[2], q.construct.bytes[3], q.construct.bytes[4]]);
    let target = (live.base + q.construct.rva + 5).wrapping_add_signed(rel as isize);
    // SAFETY: the constructor the title's call names, and its own maker of
    // these events; the object is allocated as long as the events need.
    unsafe {
        let constructor: extern "system" fn(usize, usize, usize, usize) -> usize = std::mem::transmute(target);
        let result = constructor(this, b, c, d);
        let create: extern "system" fn() -> usize = std::mem::transmute(live.base + q.event_create);
        for slot in BUILT + 1..(async_queue_size(live.table) - q.events_at) / 8 {
            ((this + q.events_at + slot * 8) as *mut usize).write(create());
        }
        // (A row for each compute id.)
        super::threads_async::queue_made(this);
        result
    }
}

/// `mov byte [rax + flag], 1` as the title has it, then the index byte:
/// the thread's number (sil) for the build's five, an added one's from
/// `added`, which are consecutive.
fn index_store_stub(s: &Subrender) -> Vec<u8> {
    let mut stub = s.index_store.old.to_vec();
    stub.extend([0x40, 0x80, 0xFE, BUILT as u8, 0x72, 0x04]); // cmp sil, 5; jb +4
    stub.extend([0x40, 0x80, 0xC6, s.added[0] - BUILT as u8]); // add sil, first - 5
    stub.extend([0x40, 0x88, 0xB0]); // mov [rax + index], sil
    stub.extend((s.index_at as u32).to_le_bytes());
    stub.push(0xC3);
    stub
}

/// `movzx r10d, byte [rax + index]` as the title has it, then the
/// thread's number from an added thread's index byte.
fn tag_stub(s: &Subrender) -> Vec<u8> {
    let mut stub = s.tag_index.old.to_vec();
    stub.extend([0x41, 0x80, 0xFA, s.added[0], 0x72, 0x04]); // cmp r10b, first; jb +4
    stub.extend([0x41, 0x83, 0xEA, s.added[0] - BUILT as u8]); // sub r10d, first - 5
    stub.push(0xC3);
    stub
}

/// Default recording-thread count when `XIAOHU_NATIVE_SUBRENDER_WORKERS` is unset.
///
/// Scales with half the effective title/frame logical processors (`6` on 6C/12T
/// or 6P+8E bound pools, `7` on 14T, `8` on 8C/16T+): avoids oversubscribing
/// 6 physical cores with 8 recording threads alongside 6 deferred-list
/// translators and trims added-slot thunk/setter-replay work from 3 threads
/// down to 1, while staying above [`BUILT`] (`5`) so the title's async-compute
/// switch remains unchanged unless the user explicitly asks for `5`.
pub(super) fn default_workers(most: usize, logical_frame_threads: usize) -> Option<usize> {
    if most <= BUILT {
        return None;
    }
    Some((logical_frame_threads / 2).clamp(BUILT + 1, most))
}

/// Recording-thread count capped by fast physical cores (`XIAOHU_NATIVE_SUBRENDER_BY_FAST=1`).
///
/// Caps [`default_workers`] at `fast_cores` (`6` on 6P+4E / 6P+8E hybrids instead of `8`, `6` on 8C/8T and 4C/8T, `8` on 8C/16T+),
/// while staying above [`BUILT`] (`5`) so the title's async-compute switch stays unchanged unless the user explicitly asks for `5`.
fn default_workers_by_fast(most: usize, logical_frame_threads: usize, fast_cores: usize) -> Option<usize> {
    if most <= BUILT {
        return None;
    }
    Some(fast_cores.min(logical_frame_threads / 2).clamp(BUILT + 1, most))
}

/// Parses `XIAOHU_NATIVE_SUBRENDER_WORKERS` if set, otherwise returns [`default_workers`].
#[cfg(test)]
fn resolve_workers(asked: Option<&str>, most: usize, logical_frame_threads: usize) -> Option<usize> {
    resolve_workers_with(asked, most, logical_frame_threads, None)
}

fn resolve_workers_with(asked: Option<&str>, most: usize, logical_frame_threads: usize, fast_cores: Option<usize>) -> Option<usize> {
    let default = || match fast_cores {
        Some(cores) => default_workers_by_fast(most, logical_frame_threads, cores),
        None => default_workers(most, logical_frame_threads),
    };
    let Some(text) = asked else {
        return default();
    };
    match text.trim().parse::<usize>() {
        Ok(n) if n <= BUILT => {
            if n < BUILT {
                tracing::warn!("recording threads: XIAOHU_NATIVE_SUBRENDER_WORKERS={text} is below {BUILT}; clamping to {BUILT}");
            }
            None
        }
        Ok(n) if n > most => {
            tracing::warn!("recording threads: XIAOHU_NATIVE_SUBRENDER_WORKERS={text} exceeds max {most}; clamping to {most}");
            (most > BUILT).then_some(most)
        }
        Ok(n) => Some(n),
        Err(_) => {
            let fallback = default();
            let shown = fallback.unwrap_or(BUILT);
            tracing::warn!("recording threads: XIAOHU_NATIVE_SUBRENDER_WORKERS={text} is not a number ({BUILT} to {most}); using {shown}");
            fallback
        }
    }
}

/// When `four_thread_keep_built` is set (`XIAOHU_NATIVE_FOUR_THREAD_WORKERS=1`, off by default),
/// the process has at most 4 usable logical threads, no explicit worker count was asked, and async
/// compute was not requested, keep the title's built-in [`BUILT`] (5) recording threads while still
/// patching its async-compute switch off.
fn keep_built_on_four(
    asked: Option<&str>,
    logical_frame_threads: usize,
    four_thread_keep_built: bool,
    keep_async: bool,
) -> bool {
    asked.is_none() && four_thread_keep_built && logical_frame_threads <= 4 && !keep_async
}

/// When `five_recorders` is set (`XIAOHU_NATIVE_FIVE_RECORDERS=1`, off by default), the process
/// has at most 8 usable logical threads, no explicit worker count was asked, and async compute was
/// not requested, keep the title's built-in [`BUILT`] (5) recording threads while still patching
/// its async-compute switch off. Also covers [`keep_built_on_four`].
fn keep_built_without_async(
    asked: Option<&str>,
    logical_frame_threads: usize,
    four_thread_keep_built: bool,
    five_recorders: bool,
    keep_async: bool,
) -> Option<&'static str> {
    if keep_built_on_four(asked, logical_frame_threads, four_thread_keep_built, keep_async) {
        Some("XIAOHU_NATIVE_FOUR_THREAD_WORKERS=1")
    } else if asked.is_none() && five_recorders && logical_frame_threads <= 8 && !keep_async {
        Some("XIAOHU_NATIVE_FIVE_RECORDERS=1")
    } else {
        None
    }
}

/// Patches only the title's async-compute switch off so keeping [`BUILT`] (5) recording threads
/// stays consistent with `threads_async::kept() == false` (`render/hooks.rs`, `engine/order.rs`).
fn disable_async_compute(s: &Subrender, base: usize) -> Result<(), String> {
    let mut new = s.async_compute.old.to_vec();
    if let Some(last) = new.last_mut() {
        *last = 0;
    }
    // SAFETY: `s` is for this exact image at `base`, bytes are verified before patching, and no title code runs yet.
    unsafe { xiaohu_native_loader::patch(base + s.async_compute.rva, s.async_compute.old, &new) }
        .map_err(|e| format!("async compute's switch at title+{:#x} not patched: {e}", s.async_compute.rva))
}

/// The recording threads to run, if more than the build's: what
/// `XIAOHU_NATIVE_SUBRENDER_WORKERS` asks for, else [`default_workers`] for the
/// effective title/frame processor pool.
fn asked(asked_env: Option<&str>, logical: usize, most: usize) -> Option<usize> {
    const SWITCH: &str = "XIAOHU_NATIVE_SUBRENDER_BY_FAST";
    let by_fast = xiaohu_native_core::processors::switch_or_intel_try(SWITCH);
    let fast_cores = by_fast.then(xiaohu_native_core::processors::fast_cores);
    let resolved = resolve_workers_with(asked_env, most, logical, fast_cores);
    if asked_env.is_none()
        && let Some(cores) = fast_cores
        && resolved < default_workers(most, logical)
    {
        let by = xiaohu_native_core::processors::intel_try_reason(SWITCH);
        tracing::info!("recording threads: capping by {cores} fast cores ({by})");
    }
    resolved
}

/// Gives the title in the image at `base` the recording threads
/// [`asked`] says, if it is a build we have the table
/// for. Call before any other hook is placed (a detour's moved
/// instructions would keep an address this aims elsewhere) and before the
/// title runs.
pub fn recording_threads(base: usize) {
    let Some(s) = xiaohu_native_game::hooks::hooks(crate::title::BUILD).and_then(|h| h.subrender) else {
        tracing::warn!("hook: none for this build (recording threads); the title keeps its {BUILT}");
        return;
    };
    let asked_env = std::env::var("XIAOHU_NATIVE_SUBRENDER_WORKERS").ok();
    let counted = xiaohu_native_core::few::counted();
    let four_keep = xiaohu_native_core::switch::on("XIAOHU_NATIVE_FOUR_THREAD_WORKERS");
    let five_keep = xiaohu_native_core::switch::on("XIAOHU_NATIVE_FIVE_RECORDERS");
    if let Some(why) = keep_built_without_async(asked_env.as_deref(), counted, four_keep, five_keep, super::threads_async::asked()) {
        match disable_async_compute(s, base) {
            Ok(()) => {
                ONE_QUEUE.store(true, Ordering::Relaxed);
                super::threads_async::puts_more(false);
                tracing::info!(
                    "recording threads: keeping title's {BUILT} on {counted} counted threads; async compute off ({why})"
                );
                return;
            }
            Err(e) => tracing::warn!("recording threads: {e}; falling back to default worker count"),
        }
    }
    // Eight at most: a recording thread's context takes a bit of a byte.
    let Some(threads) = asked(asked_env.as_deref(), counted, (BUILT + s.added.len().min(xiaohu_native_loader::MAX_ADDED)).min(8)) else { return };
    let added = &s.added[..threads - BUILT];
    let Some(tls) = xiaohu_native_loader::title_tls_index() else {
        tracing::warn!("recording threads: the title's TLS index is not known; the title keeps its {BUILT}");
        return;
    };
    let highest = *s.added.iter().max().unwrap_or(&0);

    // (Every byte of the title's asynchronous compute compared before anything is written.)
    let mut kept = if super::threads_async::asked() { super::threads_async::checked(base) } else { None };

    // 1. The arrays (and asynchronous compute's, behind them).
    let moved: Vec<xiaohu_native_loader::Moved> = s
        .tables
        .iter()
        .map(|t| xiaohu_native_loader::Moved { rva: t.rva as u32, len: t.len as u32, room: room(t, highest) as u32, sites: t.sites, extra: t.extra, fields: t.fields })
        .collect();
    let mut homes = None;
    if let Some(a) = kept {
        let with: Vec<_> = moved.iter().copied().chain(super::threads_async::moved(a)).collect();
        // SAFETY: as below. A refusal changes nothing, so the arrays without asynchronous compute's can be tried then.
        match unsafe { xiaohu_native_loader::move_data(base, &with) } {
            Ok(mut all) => {
                super::threads_async::moved_in(a, base, all.split_off(s.tables.len()), threads);
                homes = Some(all);
            }
            // (Code is being changed by then.)
            Err(e @ xiaohu_native_loader::MoveError::Protect(_)) => {
                crate::system::broken(&format!("recording threads: the title's arrays half moved: {e}"));
            }
            Err(e) => {
                tracing::warn!("async compute: its arrays not moved: {e}; it stays off");
                kept = None;
            }
        }
    }
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`; no title code has run and no hook is placed.
    let homes = match homes.map_or_else(|| unsafe { xiaohu_native_loader::move_data(base, &moved) }, Ok) {
        Ok(homes) => homes,
        Err(e) => {
            tracing::warn!("recording threads: the title's arrays not moved: {e}; the title keeps its {BUILT}");
            return;
        }
    };
    let sites: u32 = s.tables.iter().map(|t| t.sites).sum();
    tracing::debug!("hook: recording threads: {} arrays moved, {sites} instructions aimed at them", s.tables.len());
    let live = LIVE.get_or_init(|| Live { table: s, base, homes, added });
    for (i, t) in s.tables.iter().enumerate() {
        if t.fill == Fill::Ones {
            // SAFETY: elements of an array of ours.
            live.added_elements(i, |element, _| unsafe { std::ptr::write_bytes(element as *mut u8, 0xFF, t.stride) });
        }
    }

    match place(s, base, tls, threads, kept.is_some()) {
        Ok(replayed) => {
            ONE_QUEUE.store(!super::threads_async::kept(), Ordering::Relaxed);
            tracing::info!(
                "recording threads: {threads} (index bytes {added:?} for the added ones), {replayed} setters reach each; async compute {}",
                if super::threads_async::kept() { "on" } else { "off" }
            );
        }
        Err(e) => tracing::warn!("recording threads: {e}; the title keeps its {BUILT}"),
    }
}

/// Steps 3 to 5, the count last: with any of them missing the title keeps
/// its five threads.
fn place(s: &'static Subrender, base: usize, tls: u32, threads: usize, keep_async: bool) -> Result<usize, String> {
    // SAFETY (every call below): the table is for this exact image (its
    // hash), mapped at `base`; each patch compares the bytes it replaces,
    // each detour decodes the function it is placed in, and no title code
    // runs yet.
    let patch = |what: &str, rva: usize, old: &[u8], new: &[u8]| unsafe {
        xiaohu_native_loader::patch(base + rva, old, new).map_err(|e| format!("{what} at title+{rva:#x} not patched: {e}"))
    };
    let ends = |starts: &[usize]| -> Result<Vec<(usize, usize)>, String> {
        let rvas: Vec<u32> = starts.iter().map(|&f| f as u32).collect();
        unsafe { xiaohu_native_loader::function_ends(base, &rvas) }
            .iter()
            .zip(starts)
            .map(|(end, &start)| end.map(|end| (base + start, base + end as usize)).ok_or(format!("title+{start:#x} is no function of the image")))
            .collect()
    };
    let detour = |what: &str, rva: usize, hook: usize, original: &AtomicUsize| -> Result<(), String> {
        let (start, end) = ends(&[rva])?[0];
        unsafe { xiaohu_native_loader::detour_found(start, end, hook, original) }.map_err(|e| format!("{what} at title+{rva:#x} not placed: {e}"))
    };
    let with_last = |site: &xiaohu_native_game::subrender::Site, last: &[u8]| -> Vec<u8> {
        let mut new = site.old.to_vec();
        let at = new.len() - last.len();
        new[at..].copy_from_slice(last);
        new
    };

    // 3. The setters.
    xiaohu_native_loader::replay_bytes(tls, s.flag_at, s.index_at);
    let dirty = LIVE.get().map_or(0, |live| live.homes[s.dirty_words]);
    xiaohu_native_loader::replay_dirty(std::array::from_fn(|row| dirty + s.tables[s.dirty_words].rows[row]));
    let starts: Vec<usize> = s.replay.iter().map(|&(start, _)| start).collect();
    let functions: Vec<(usize, usize, u32)> = ends(&starts)?.iter().zip(s.replay).map(|(&(start, end), &(_, dirty))| (start, end, dirty)).collect();
    let failed = unsafe { xiaohu_native_loader::replay_install(&functions) };
    if let Some((at, e)) = failed.first() {
        return Err(format!("{} of {} setters not detoured, the first at {at:#x}: {e}", failed.len(), s.replay.len()));
    }

    // 5. Arrays inside objects, and elements the title constructs.
    let p = &s.particles;
    let (arrays, size) = particle_arrays(s);
    patch("the particle manager's size", p.alloc.rva, p.alloc.old, &with_last(&p.alloc, &(size as u32).to_le_bytes()))?;
    patch("the particle manager's size", p.free.rva, p.free.old, &with_last(&p.free, &(size as u32).to_le_bytes()))?;
    detour("the particle manager's constructor", p.constructor, particles as *const () as usize, &PARTICLES)?;
    for &(rva, array) in p.uses {
        patch("a particle array's offset", rva, &(p.arrays[array].0 as u32).to_le_bytes(), &(arrays[array].0 as u32).to_le_bytes())?;
    }
    let q = &s.async_queue;
    let size = (async_queue_size(s) as u32).to_le_bytes();
    patch("the async queue's size", q.alloc.rva, q.alloc.old, &with_last(&q.alloc, &size))?;
    patch("the async queue's size", q.free.rva, q.free.old, &with_last(&q.free, &size))?;
    unsafe { xiaohu_native_loader::call_site(base + q.construct.rva, &q.construct.bytes, async_queue as *const () as usize) }
        .map_err(|e| format!("the async queue's constructor call not replaced: {e}"))?;
    for (k, b) in s.built.iter().enumerate() {
        unsafe { xiaohu_native_loader::call_after(base + b.call.rva, &b.call.bytes, built, k) }
            .map_err(|e| format!("the call at title+{:#x} not replaced: {e}", b.call.rva))?;
    }
    for (site, size) in s.grown {
        patch("an object's size", site.rva, site.old, &with_last(site, &size.to_le_bytes()))?;
    }
    detour("the slot viewports' maker", s.slot_viewports.create, viewports_create as *const () as usize, &VIEWPORTS_CREATE)?;
    detour("the slot viewports' refresh", s.slot_viewports.refresh, viewports_refresh as *const () as usize, &VIEWPORTS_REFRESH)?;
    detour("the reset of an array", s.reset.0, reset as *const () as usize, &RESET)?;

    // 4. Counted or encoded by thread.
    unsafe { xiaohu_native_loader::call_stub(base + s.tag_index.rva, s.tag_index.old, &tag_stub(s)) }
        .map_err(|e| format!("the waiter's tag at title+{:#x} not patched: {e}", s.tag_index.rva))?;
    unsafe { xiaohu_native_loader::call_stub(base + s.index_store.rva, s.index_store.old, &index_store_stub(s)) }
        .map_err(|e| format!("the index byte's store at title+{:#x} not patched: {e}", s.index_store.rva))?;
    // Every rank the table of ours has an entry for; the title fills as
    // many as it has threads and the rest stay 0, which is what a rank
    // without an entry gets.
    for bound in &s.rank_bounds {
        patch("a rank bound", bound.rva, bound.old, &with_last(bound, &[(BUILT + s.added.len() - 1) as u8]))?;
    }
    let routines: [unsafe extern "C" fn(); 6] = [
        xiaohu_native_track_load_first,
        xiaohu_native_track_store_first,
        xiaohu_native_track_clear_second,
        xiaohu_native_track_load_second,
        xiaohu_native_track_store_second,
        xiaohu_native_track_clear_first,
    ];
    for (site, routine) in s.track_slots.iter().zip(routines) {
        // `jmp [rip]` and the routine's address: the title's call of the
        // stub goes on into the routine, which returns to the title.
        let mut stub = vec![0xFF, 0x25, 0, 0, 0, 0];
        stub.extend((routine as usize as u64).to_le_bytes());
        unsafe { xiaohu_native_loader::call_stub(base + site.rva, site.old, &stub) }
            .map_err(|e| format!("a state record's slot at title+{:#x} not patched: {e}", site.rva))?;
    }
    let views: [unsafe extern "C" fn(); 2] = [xiaohu_native_shadow_view_r12, xiaohu_native_shadow_view_r15];
    for (site, routine) in s.shadow_views.iter().zip(views) {
        let mut stub = vec![0xFF, 0x25, 0, 0, 0, 0];
        stub.extend((routine as usize as u64).to_le_bytes());
        unsafe { xiaohu_native_loader::call_stub(base + site.rva, site.old, &stub) }
            .map_err(|e| format!("a shadow map's view at title+{:#x} not patched: {e}", site.rva))?;
    }
    unsafe { xiaohu_native_loader::call_after(base + s.track_made.rva, &s.track_made.bytes, track_made, 0) }
        .map_err(|e| format!("the state record's clearing at title+{:#x} not replaced: {e}", s.track_made.rva))?;
    patch("the contexts' slot mask", s.context_slots.rva, s.context_slots.old, &with_last(&s.context_slots, &[((1u32 << threads) - 1) as u8]))?;
    detour("frame_run_render_phases", s.run_phases, run_phases as *const () as usize, &RUN_PHASES)?;
    // (Its places changed, or, with nothing of them written, the title's switch off.)
    let on = keep_async && super::threads_async::keep(base).inspect_err(|e| tracing::warn!("async compute: {e}; it stays off")).is_ok();
    super::threads_async::puts_more(on);
    if !on {
        patch("async compute's switch", s.async_compute.rva, s.async_compute.old, &with_last(&s.async_compute, &[0]))?;
    }
    patch("the count", s.count.rva, s.count.old, &with_last(&s.count, &(threads as u32).to_le_bytes()))?;
    Ok(s.replay.len())
}
