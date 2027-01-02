//! Memory the engine writes for the card and reads itself: the processor's own, with a copy on the card.
//!
//! On the console three of the frame heaps and a few pools (what is placed in the world, draws, transforms) are memory the processor keeps
//! in its caches, and the card does not look into those. So the engine says of every stretch when it is done with it, and has the caches
//! written back: of the frame heaps once a frame, in a job whose end the card waits for, and piece by piece of what is added later. (One
//! function does it, called from 33 places.)
//!
//! On a PC such memory is ordinary memory, which the card reads over the bus, and it reads much of it in small pieces: 1.5 ms of a frame at
//! 2560x1440. In the card's memory it cannot be: the processor reads that 65 times slower, and the game went at 12 frames a second. So there
//! are both, and a stretch goes to the card when the engine says that it is done. The rule is the engine's own; nothing is watched, compared
//! or guessed.
//!
//! The engine forgets one thing, which nobody sees on the console because the caches are small there and what is in them reaches the memory
//! soon enough: the record of a draw that no batch takes ([`super::hooks`], `draw_described`). We say that for it.
//! `XIAOHU_NATIVE_PC_RENDER_CACHED_CHECK=1` looks for more of that kind, in the frame heaps at each of their turns and in all of it now and then.
//!
//! Exactly the bytes that were named are copied, though the console writes back whole lines of a cache: two threads that are done with
//! neighbours in one line would else put the other's old bytes over its new ones.
//!
//! What the job copies is large, and threads go on with the lasting data in it. A cache has the newest bytes whoever writes them back; of two
//! copies the last one stays, and that may have begun first. So the job looks after each [`BLOCK`] whether somebody was done with a piece of
//! it meanwhile, and copies that block again.
use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::hash::{DefaultHasher, Hasher};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Acquire, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Instant;

use windows_sys::Win32::System::Memory::{GetWriteWatch, ResetWriteWatch};

use crate::engine::parts::{LASTING_WATCH, cached_slots_on};

/// `WRITE_WATCH_FLAG_RESET` from `winbase.h`.
const WRITE_WATCH_FLAG_RESET: u32 = 0x01;

/// A line of a cache, and what the card's memory is best written in.
const LINE: usize = 64;
/// What the check looks at in one piece.
const PAGE: usize = 4096;
/// A large stretch is copied in blocks of this many bytes, each until nobody was at work in it.
const BLOCK: usize = 64 << 10;
/// The card's copy gets its memory in parts of this many bytes, where it comes as it is needed ([`Cached::in_parts`]).
pub(super) const PART: usize = 1 << 20;
/// From this many bytes on the time of a copy is taken.
const LARGE: usize = 64 << 10;
/// One stretch in [`Cached::sent`]; the bytes lie below.
const ONE: u64 = 1 << 40;
/// Shards for [`Cached::sent`] so worker threads do not bounce one cache line thousands of times per frame.
const SENT_SHARDS: usize = 32;
/// Per-thread isolated writer slots for [`Cached::writers`] (`XIAOHU_NATIVE_PC_CACHED_SLOTS=1`).
const WRITER_SLOTS: usize = 64;
/// Packed [`WriterSlot::state`] layout: low 16 bits = 64 KiB block tag (`SLOT_ALL_BLOCKS` for multi-block or `>= 0xFFFF`),
/// bit 16 = active writer flag, high 47 bits = monotonic per-slot write version.
const SLOT_TAG_MASK: u64 = 0xFFFF;
const SLOT_ALL_BLOCKS: u64 = 0xFFFF;
const SLOT_ACTIVE: u64 = 1u64 << 16;
const SLOT_VER_SHIFT: u32 = 17;
const SLOT_VER_MASK: u64 = (1u64 << 47) - 1;

/// Bits of [`Cached::pieces`]: low 24 bits count active `written_back` writers, upper 40 bits count monotonic versions.
const ACTIVE_MASK: u64 = (1u64 << 24) - 1;
const VER_ONE: u64 = 1u64 << 24;
const UNSYNCED: u64 = u64::MAX;

static NEXT_CACHED_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static WRITER_SLOT: Cell<(u64, usize)> = const { Cell::new((0, usize::MAX)) };
}

#[repr(align(64))]
struct PaddedU64(AtomicU64);

/// One thread's private cache line for [`Cached::written_back`] when `XIAOHU_NATIVE_PC_CACHED_SLOTS=1`.
#[repr(align(64))]
struct WriterSlot {
    state: AtomicU64,
    stretches: AtomicU64,
    bytes: AtomicU64,
}

impl WriterSlot {
    fn new() -> Self {
        Self { state: AtomicU64::new(0), stretches: AtomicU64::new(0), bytes: AtomicU64::new(0) }
    }
}

/// Whether an isolated writer slot whose state moved from `before` to `after` may have overlapped 64 KiB block `b`.
#[inline]
fn slot_may_overlap_block(before: u64, after: u64, b: usize) -> bool {
    if before == after && (before & SLOT_ACTIVE) == 0 {
        return false;
    }
    let b_ver = before >> SLOT_VER_SHIFT;
    let a_ver = after >> SLOT_VER_SHIFT;
    let dv = a_ver.wrapping_sub(b_ver) & SLOT_VER_MASK;
    let b_active = (before & SLOT_ACTIVE) != 0;
    let hits = |state: u64| {
        let tag = (state & SLOT_TAG_MASK) as usize;
        tag == SLOT_ALL_BLOCKS as usize || tag == b
    };
    match dv {
        0 => b_active && hits(before),
        1 => (b_active && hits(before)) || hits(after),
        _ => true,
    }
}

/// Shadow copy of `turns.rs` lasting data so unchanged 64-byte lines do not hit PCIe write-combined memory every frame.
struct LastingShadow {
    off: usize,
    len: usize,
    first_block: usize,
    bytes: Box<[u8]>,
    /// Upper-40-bit version of `pieces[block]` last synchronized into `bytes` (`UNSYNCED` if invalidated).
    synced: Box<[u64]>,
}

impl LastingShadow {
    fn new(off: usize, len: usize) -> Self {
        let first_block = off / BLOCK;
        let last_block = (off + len - 1) / BLOCK;
        let blocks = last_block - first_block + 1;
        Self {
            off,
            len,
            first_block,
            bytes: vec![0u8; len].into_boxed_slice(),
            synced: vec![UNSYNCED; blocks].into_boxed_slice(),
        }
    }
}

/// `XIAOHU_NATIVE_CACHED_LASTING_DIFF`: `0` off (default: to compare took longer than to send, by its contributor's own measurement), `1` skip clean lines,
/// `2` count dirty bytes while still writing all lines.
pub(super) fn lasting_diff_mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("XIAOHU_NATIVE_CACHED_LASTING_DIFF").ok().as_deref().map(str::trim) {
        Some("1") => 1,
        Some("2") => 2,
        _ => 0,
    })
}

/// `XIAOHU_NATIVE_CACHED_LASTING_WATCH`: off by default (`1` turns it on; a part, [`LASTING_WATCH`]). Uses `MEM_WRITE_WATCH` on the ordinary half of the
/// frames' data so `written_back_lasting` copies only the 4 KiB pages the processor wrote since the previous frame (after dude-VIctory-lmao,
/// GPL-3.0-or-later).
///
/// What it costs is not in the pass alone. Windows takes the right to write from every page it has named, and the thread that writes one first gets a fault:
/// 0.43 microseconds on a Ryzen 7 9800X3D (measured 31 Dec 2026, one thread; with six others at work 0.47), where to copy a page as ever takes 0.24. The
/// asking is 20 to 70 microseconds a pass, and reaches every processor that runs a thread of ours. So it is worth it while fewer than a third of the pages
/// are written in a frame, and the faults are the engine's threads' own, where the copy was a job's beside them.
pub(super) fn lasting_watch_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| LASTING_WATCH.wanted())
}

/// Scratch state for `MEM_WRITE_WATCH` incremental copying of `turns.rs` lasting data.
struct LastingWatch {
    off: usize,
    len: usize,
    page_start: usize,
    region_len: usize,
    addrs: Vec<*mut c_void>,
}

// SAFETY: `addrs` holds raw page addresses returned by `GetWriteWatch`, used solely as integer offsets while guarded by the mutex.
unsafe impl Send for LastingWatch {}

enum WatchState {
    Unprimed,
    Primed(LastingWatch),
    Disabled,
}

fn sent_shard() -> usize {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    thread_local! {
        static SLOT: usize = NEXT.fetch_add(1, Relaxed) % SENT_SHARDS;
    }
    SLOT.with(|&slot| slot)
}

pub(crate) struct Cached {
    /// Where the processor has it, and where it finds the card's copy.
    own: usize,
    card: usize,
    len: usize,
    /// Or, with `XIAOHU_NATIVE_SPARSE_FRAMES_COPY=1`, where it finds each [`PART`] of the copy (0: that has no memory yet, for nobody was done with a byte
    /// of it and the card was to write none). What has some keeps it.
    parts: Option<Box<[AtomicUsize]>>,
    /// Since the last line: how many stretches ([`ONE`] each) and bytes, sharded per thread so thousands of calls a frame do not bounce one cache line;
    /// and the bytes and the nanoseconds of the large ones.
    sent: Box<[PaddedU64; SENT_SHARDS]>,
    large: AtomicU64,
    ns: AtomicU64,
    /// Unique id for binding thread-local [`WRITER_SLOT`] indices to this instance.
    id: u64,
    /// Per-thread isolated writer slots (`XIAOHU_NATIVE_PC_CACHED_SLOTS=1`), eliminating shared `pieces[b]` cache-line contention.
    writers: Box<[WriterSlot]>,
    writer_count: AtomicUsize,
    writers_reported: Mutex<(u64, u64)>,
    /// Of each block: active `written_back` writers (low 24 bits) + version (high 40 bits), cache-line padded to avoid false sharing across workers;
    /// and how many blocks were copied again since the last line.
    pieces: Box<[PaddedU64]>,
    again: AtomicU64,
    /// Optional shadow copy for `turns.rs` lasting data (`written_back_lasting`), serialized by mutex.
    lasting: Mutex<Option<LastingShadow>>,
    lasting_checked: AtomicU64,
    lasting_dirty: AtomicU64,
    lasting_full: AtomicU64,
    /// Optional `MEM_WRITE_WATCH` state for `turns.rs` lasting data (`written_back_lasting`).
    lasting_watch: Option<Mutex<WatchState>>,
    watch_checked: AtomicU64,
    watch_dirty: AtomicU64,
    watch_pages: AtomicU64,
    watch_full: AtomicU64,
    /// The passes that asked Windows, and their nanoseconds, the asking with them.
    watch_passes: AtomicU64,
    watch_ns: AtomicU64,
    /// With `XIAOHU_NATIVE_PC_RENDER_CACHED_CHECK=1`.
    watch: Option<Watch>,
}

/// What the engine said, to find what it did not.
struct Watch {
    /// What the card must have.
    shadow: Mutex<Vec<u8>>,
    /// Who said something: the place in the engine's code, how often, and of how many bytes.
    who: Mutex<HashMap<usize, (u64, u64)>>,
    /// Pages with bytes it had not said when last looked at, each with a mark of what was in it.
    open: Mutex<Vec<(usize, u64)>>,
}

impl Watch {
    fn new(len: usize) -> Watch {
        Watch { shadow: Mutex::new(vec![0; len]), who: Mutex::default(), open: Mutex::default() }
    }

    fn shadow(&self) -> MutexGuard<'_, Vec<u8>> {
        self.shadow.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Bytes that are others now than the engine last said: where a stretch of them begins, its length, and how many of it they are.
pub(crate) type Unsaid = (usize, usize, usize);

/// Whether what the engine never said is looked for.
pub(super) fn checked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("XIAOHU_NATIVE_PC_RENDER_CACHED_CHECK").is_ok_and(|v| v.trim() == "1"))
}

impl Cached {
    /// # Safety
    /// Both are `len` bytes of nought, mapped for as long as this lives, and lie alike within a [`LINE`].
    #[allow(dead_code)]
    pub(crate) unsafe fn new(own: usize, card: usize, len: usize) -> Cached {
        // SAFETY: caller's contract.
        unsafe { Self::new_with_watch(own, card, len, false) }
    }

    /// As [`Self::new`], with `write_watch = true` when `[own, own + len)` was allocated with `MEM_WRITE_WATCH`.
    ///
    /// # Safety
    /// As [`Self::new`]. If `write_watch` is true, `[own, own + len)` must belong to a `MEM_WRITE_WATCH` `VirtualAlloc` region.
    pub(crate) unsafe fn new_with_watch(own: usize, card: usize, len: usize, write_watch: bool) -> Cached {
        debug_assert_eq!(own % LINE, card % LINE);
        let none = || AtomicU64::new(0);
        let sent = Box::new(std::array::from_fn(|_| PaddedU64(AtomicU64::new(0))));
        let writers = (0..WRITER_SLOTS).map(|_| WriterSlot::new()).collect();
        let pieces = (0..len.div_ceil(BLOCK)).map(|_| PaddedU64(AtomicU64::new(0))).collect();
        let watch_ok = write_watch
            && own.is_multiple_of(PAGE)
            && len >= PAGE
            && len.is_multiple_of(PAGE)
            // SAFETY: `[own, own + len)` is a live `MEM_WRITE_WATCH` region by caller's contract.
            && unsafe { ResetWriteWatch(own as *const c_void, len) } == 0;
        Cached {
            own,
            card,
            len,
            parts: None,
            sent,
            large: none(),
            ns: none(),
            id: NEXT_CACHED_ID.fetch_add(1, Relaxed),
            writers,
            writer_count: AtomicUsize::new(0),
            writers_reported: Mutex::new((0, 0)),
            pieces,
            again: none(),
            lasting: Mutex::new(None),
            lasting_checked: none(),
            lasting_dirty: none(),
            lasting_full: none(),
            lasting_watch: watch_ok.then(|| Mutex::new(WatchState::Unprimed)),
            watch_checked: none(),
            watch_dirty: none(),
            watch_pages: none(),
            watch_full: none(),
            watch_passes: none(),
            watch_ns: none(),
            watch: checked().then(|| Watch::new(len)),
        }
    }

    /// The card's copy has no memory yet (`card` was 0): each [`PART`] of it gets some ([`Self::part_is_at`]) before the first bytes go there.
    pub(super) fn in_parts(mut self) -> Cached {
        self.parts = Some((0..self.len.div_ceil(PART)).map(|_| AtomicUsize::new(0)).collect());
        self
    }

    /// Whether a stretch reaches into a part of the copy that has no memory yet. (Asked with every stretch: one look where all of the copy has some.)
    #[inline]
    pub(super) fn lacks(&self, at: usize, bytes: usize) -> bool {
        let Some(parts) = &self.parts else { return false };
        let Some((off, n)) = self.inside(at, bytes) else { return false };
        parts[off / PART..=(off + n - 1) / PART].iter().any(|p| p.load(Acquire) == 0)
    }

    /// Those parts, each with how many granules of `granule` bytes it has (the last one may be short).
    pub(super) fn wanting(&self, at: usize, bytes: usize, granule: usize) -> Vec<(usize, usize)> {
        let (Some(parts), Some((off, n))) = (&self.parts, self.inside(at, bytes)) else { return Vec::new() };
        let without = (off / PART..=(off + n - 1) / PART).filter(|&i| parts[i].load(Acquire) == 0);
        without.map(|i| (i, (self.len - i * PART).min(PART).div_ceil(granule))).collect()
    }

    /// The processor finds a part of the card's copy at `card`, all nought, and the card finds it too: bytes go there from now on.
    pub(super) fn part_is_at(&self, part: usize, card: usize) {
        debug_assert_eq!(card % LINE, self.own % LINE);
        if let Some(parts) = &self.parts {
            parts[part].store(card, SeqCst);
        }
    }

    /// Goes through `n` bytes at `off`: for each piece its place in here, where the card's copy of it lies, and its bytes. (A part that found no memory is
    /// left out: the card reads noughts there, and the log has said so.)
    #[inline]
    fn pieces_of(&self, off: usize, n: usize, mut each: impl FnMut(usize, usize, usize)) {
        let Some(parts) = &self.parts else { return each(off, self.card + off, n) };
        let mut from = off;
        while from < off + n {
            let to = ((from / PART + 1) * PART).min(off + n);
            match parts[from / PART].load(Acquire) {
                0 => {}
                card => each(from, card + from % PART, to - from),
            }
            from = to;
        }
    }

    /// Whether `MEM_WRITE_WATCH` incremental copying is active for `written_back_lasting`.
    pub(super) fn write_watch_active(&self) -> bool {
        self.lasting_watch.is_some()
    }

    #[inline]
    fn writer_slot(&self) -> Option<usize> {
        let (cached_id, idx) = WRITER_SLOT.get();
        if cached_id == self.id {
            return (idx < WRITER_SLOTS).then_some(idx);
        }
        self.claim_writer_slot()
    }

    #[cold]
    fn claim_writer_slot(&self) -> Option<usize> {
        if self.writer_count.load(Relaxed) >= WRITER_SLOTS {
            WRITER_SLOT.set((self.id, WRITER_SLOTS));
            return None;
        }
        // `SeqCst` so `copy_block_checked` observes the new slot after `_mm_mfence()` or finishes before it starts.
        let idx = self.writer_count.fetch_add(1, SeqCst);
        let slot = idx.min(WRITER_SLOTS);
        WRITER_SLOT.set((self.id, slot));
        (idx < WRITER_SLOTS).then_some(idx)
    }

    /// The engine is done with a stretch of memory: the card is to see it. `false`: nothing of it is in here.
    ///
    /// # Safety
    /// As the engine promises: the stretch is memory of its own, and nobody writes to it now.
    pub(crate) unsafe fn written_back(&self, at: usize, bytes: usize) -> bool {
        let Some((off, n)) = self.inside(at, bytes) else { return false };
        let began = (n >= LARGE).then(Instant::now);
        let first_b = off / BLOCK;
        let last_b = (off + n - 1) / BLOCK;
        if cached_slots_on() && lasting_diff_mode() == 0 {
            if let Some(idx) = self.writer_slot() {
                let tag = if first_b == last_b && first_b < SLOT_ALL_BLOCKS as usize {
                    first_b as u64
                } else {
                    SLOT_ALL_BLOCKS
                };
                let slot = &self.writers[idx];
                let prev = slot.state.load(Relaxed);
                let next_ver = ((prev >> SLOT_VER_SHIFT).wrapping_add(1) & SLOT_VER_MASK) << SLOT_VER_SHIFT;
                // First: private-L1 `LOCK XCHG` publishes active writer + bumped version before copying.
                slot.state.swap(next_ver | SLOT_ACTIVE | tag, SeqCst);
                // SAFETY: inside; trailing `SeqCst` swap below executes `LOCK XCHG`, draining WC/NT stores on x86-64.
                unsafe { self.copy_slot_nofence(off, n) };
                slot.state.swap(next_ver | tag, SeqCst);
                slot.stretches.store(slot.stretches.load(Relaxed).wrapping_add(1), Relaxed);
                slot.bytes.store(slot.bytes.load(Relaxed).wrapping_add(n as u64), Relaxed);
                if let Some(began) = began {
                    self.large.fetch_add(n as u64, Relaxed);
                    self.ns.fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
                }
                return true;
            }
        }
        let range = first_b..=last_b;
        // (First: who is copying the block sees an active writer and bumped version, or is over before this begins.)
        self.pieces[range.clone()].iter().for_each(|p| _ = p.0.fetch_add(VER_ONE | 1, SeqCst));
        // SAFETY: inside; the rest is the caller's.
        unsafe { self.copy(off, n) };
        self.pieces[range].iter().for_each(|p| _ = p.0.fetch_sub(1, SeqCst));
        self.said(n, began);
        true
    }

    /// The same for a large stretch in which threads may be at work: whatever they are done with, here too, the card has their newest bytes in
    /// the end.
    ///
    /// # Safety
    /// The stretch is memory of the engine's. What is written to it meanwhile is said to be done, or comes with the next call.
    pub(crate) unsafe fn written_back_whole(&self, at: usize, bytes: usize) {
        // SAFETY: inside; `whole` executes `_mm_mfence()` after every block, so omit the redundant per-block `_mm_sfence()`.
        self.whole(at, bytes, |off, n| unsafe { self.copy_nofence(off, n) });
    }

    /// Copies the engine's persistent lasting-data pool (`turns.rs`), using `MEM_WRITE_WATCH` when enabled and available to copy only dirty
    /// 4 KiB pages, or the opt-in shadow comparison when `XIAOHU_NATIVE_CACHED_LASTING_DIFF` is set, otherwise copying the stretch whole.
    ///
    /// # Safety
    /// As [`Self::written_back_whole`].
    pub(crate) unsafe fn written_back_lasting(&self, at: usize, bytes: usize) {
        // SAFETY: caller's contract.
        unsafe { self.written_back_lasting_as(at, bytes, LASTING_WATCH.works()) };
    }

    /// As [`Self::written_back_lasting`]. `watching`: where Windows watches the pages, those it names are what is copied. Held off, all of it goes, and
    /// Windows keeps its marks (nobody takes them away, so no write faults for them either): the next pass that asks is told every page written since the
    /// last one that did.
    ///
    /// # Safety
    /// As [`Self::written_back_whole`].
    unsafe fn written_back_lasting_as(&self, at: usize, bytes: usize, watching: bool) {
        if self.watch.is_some() {
            // SAFETY: caller's contract.
            unsafe { self.written_back_whole(at, bytes) };
            return;
        }
        // (A copy in parts is in no one place to compare it at: [`Space::arena`] makes none where this is asked for, and here it would not be done.)
        let mode = if self.parts.is_some() { 0 } else { lasting_diff_mode() };
        if mode != 0 {
            // SAFETY: caller's contract.
            unsafe { self.written_back_lasting_with(at, bytes, mode == 1) };
            return;
        }
        if self.lasting_watch.is_some() && watching {
            // SAFETY: caller's contract.
            unsafe { self.written_back_lasting_watch(at, bytes) };
            return;
        }
        // SAFETY: caller's contract.
        unsafe { self.written_back_whole(at, bytes) };
    }

    /// # Safety
    /// As [`Self::written_back_whole`]; `[self.own, self.own + self.len)` is backed by `MEM_WRITE_WATCH`.
    unsafe fn written_back_lasting_watch(&self, at: usize, bytes: usize) {
        // SAFETY: inside; `written_back_lasting_watch_with` executes `_mm_mfence()` after every block/sub-run.
        unsafe { self.written_back_lasting_watch_with(at, bytes, |o, k| self.copy_nofence(o, k)) };
    }

    /// # Safety
    /// As [`Self::written_back_lasting_watch`].
    unsafe fn written_back_lasting_watch_with(&self, at: usize, bytes: usize, copy: impl Fn(usize, usize)) {
        let Some((off, n)) = self.inside(at, bytes) else { return };
        let Some(state) = &self.lasting_watch else {
            self.whole(at, bytes, copy);
            return;
        };
        let start = self.own + off;
        let end = start + n;
        let page_start = start & !(PAGE - 1);
        let page_end = end.next_multiple_of(PAGE);
        if page_start < self.own || page_end > self.own + self.len {
            self.whole(at, bytes, copy);
            return;
        }
        let region_len = page_end - page_start;
        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
        let needs_init = match &*guard {
            WatchState::Disabled => {
                drop(guard);
                self.whole(at, bytes, copy);
                return;
            }
            WatchState::Unprimed => true,
            WatchState::Primed(w) => w.off != off || w.len != n,
        };
        if needs_init {
            // Touch every page before resetting write-watch so demand-zero faults are settled before frame 1.
            for page in (page_start..page_end).step_by(PAGE) {
                // SAFETY: readable byte inside `[self.own, self.own + self.len)`.
                let _ = unsafe { (page as *const u8).read_volatile() };
            }
            // Reset BEFORE the full sync so any write made during the initial copy marks its page dirty for the next frame.
            // SAFETY: `[page_start, page_start + region_len)` lies inside the live `MEM_WRITE_WATCH` region.
            let rc = unsafe { ResetWriteWatch(page_start as *const c_void, region_len) };
            if rc != 0 {
                *guard = WatchState::Disabled;
                tracing::warn!("PC renderer: ResetWriteWatch failed ({rc}); copying lasting data whole from now on");
                drop(guard);
                self.whole(at, bytes, copy);
                return;
            }
            *guard = WatchState::Primed(LastingWatch {
                off,
                len: n,
                page_start,
                region_len,
                addrs: vec![std::ptr::null_mut(); region_len / PAGE + 16],
            });
            self.whole(at, bytes, copy);
            drop(guard);
            self.watch_checked.fetch_add(n as u64, Relaxed);
            self.watch_dirty.fetch_add(n as u64, Relaxed);
            self.watch_full.fetch_add(1, Relaxed);
            return;
        }
        let began = Instant::now();
        let WatchState::Primed(w) = &mut *guard else { unreachable!() };
        let mut count = w.addrs.len();
        let mut gran = 0u32;
        // Reset before copying so any write made while this pass copies re-marks its page for the next call.
        // SAFETY: `[w.page_start, w.page_start + w.region_len)` is a live `MEM_WRITE_WATCH` sub-range and `w.addrs` has `count` slots.
        let rc = unsafe { GetWriteWatch(WRITE_WATCH_FLAG_RESET, w.page_start as *const c_void, w.region_len, w.addrs.as_mut_ptr(), &mut count, &mut gran) };
        if rc != 0 || gran as usize != PAGE {
            *guard = WatchState::Disabled;
            tracing::warn!("PC renderer: GetWriteWatch failed (rc={rc}, gran={gran}); copying lasting data whole from now on");
            drop(guard);
            self.whole(at, bytes, copy);
            return;
        }
        if count > w.region_len / PAGE || count >= w.addrs.len() {
            // SAFETY: as above.
            let _ = unsafe { ResetWriteWatch(w.page_start as *const c_void, w.region_len) };
            self.whole(at, bytes, copy);
            drop(guard);
            self.watch_checked.fetch_add(n as u64, Relaxed);
            self.watch_dirty.fetch_add(n as u64, Relaxed);
            self.watch_full.fetch_add(1, Relaxed);
            return;
        }
        let pages = &mut w.addrs[..count];
        if pages.len() > 1 {
            pages.sort_unstable_by_key(|p| *p as usize);
        }
        let mut copied = 0usize;
        let mut i = 0usize;
        while i < pages.len() {
            let run_start = pages[i] as usize;
            let mut run_end = run_start.saturating_add(PAGE);
            i += 1;
            while i < pages.len() {
                let next = pages[i] as usize;
                if next == run_end {
                    run_end = run_end.saturating_add(PAGE);
                    i += 1;
                } else if next < run_end {
                    i += 1;
                } else {
                    break;
                }
            }
            let mut from = run_start.max(start);
            let limit = run_end.min(end);
            while from < limit {
                let chunk_off = from - self.own;
                let b = chunk_off / BLOCK;
                let block_end = self.own + (b + 1) * BLOCK;
                let to = limit.min(block_end);
                let chunk_len = to - from;
                self.copy_block_checked(b, || copy(chunk_off, chunk_len));
                copied += chunk_len;
                from = to;
            }
        }
        drop(guard);
        self.watch_checked.fetch_add(n as u64, Relaxed);
        self.watch_dirty.fetch_add(copied as u64, Relaxed);
        self.watch_pages.fetch_add(count as u64, Relaxed);
        self.watch_passes.fetch_add(1, Relaxed);
        self.watch_ns.fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
        self.said(copied, Some(began));
    }

    /// # Safety
    /// As [`Self::written_back_whole`].
    unsafe fn written_back_lasting_with(&self, at: usize, bytes: usize, skip_clean: bool) {
        let Some((off, n)) = self.inside(at, bytes) else { return };
        let began = Instant::now();
        let mut guard = self.lasting.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.as_ref().is_some_and(|s| s.off == off && s.len == n) {
            *guard = Some(LastingShadow::new(off, n));
        }
        let sh = guard.as_mut().unwrap();
        let mut from = off;
        let mut dirty_total = 0usize;
        let mut written_total = 0usize;
        let mut full_blocks = 0u64;
        while from < off + n {
            let b = from / BLOCK;
            let rel = b - sh.first_block;
            let to = ((b + 1) * BLOCK).min(off + n);
            let len = to - from;
            let sh_off = from - off;
            let own_p = (self.own + from) as *const u8;
            let card_p = (self.card + from) as *mut u8;
            let shadow_p = unsafe { sh.bytes.as_mut_ptr().add(sh_off) };
            let block = &self.pieces[b].0;
            for _ in 0..1000 {
                let before = block.load(Acquire);
                let idle = (before & ACTIVE_MASK) == 0;
                let ver = before >> 24;
                let can_skip = skip_clean && idle && sh.synced[rel] == ver;
                // SAFETY: disjoint valid slices within `self.own`, `self.card`, and `sh.bytes`.
                let changed = unsafe { diff_copy_wc(own_p, card_p, shadow_p, len, can_skip, false) };
                if !can_skip || changed != 0 {
                    // Flush WC stores before re-checking `pieces[b]`.
                    // SAFETY: every x86-64 processor has `_mm_mfence`.
                    unsafe { std::arch::x86_64::_mm_mfence() };
                }
                let after = block.load(Acquire);
                if after == before {
                    dirty_total += changed;
                    written_total += if can_skip { changed } else { len };
                    if !can_skip {
                        full_blocks += 1;
                        sh.synced[rel] = if idle { ver } else { UNSYNCED };
                    }
                    break;
                }
                sh.synced[rel] = UNSYNCED;
                self.again.fetch_add(1, Relaxed);
            }
            from = to;
        }
        drop(guard);
        self.lasting_checked.fetch_add(n as u64, Relaxed);
        self.lasting_dirty.fetch_add(dirty_total as u64, Relaxed);
        self.lasting_full.fetch_add(full_blocks, Relaxed);
        self.said(written_total, Some(began));
    }

    /// Runs `copy` for a slice inside 64 KiB block `b`, retrying if any concurrent `written_back`
    /// (via `pieces[b]` or an isolated writer slot) may have overlapped block `b`.
    fn copy_block_checked(&self, b: usize, copy: impl Fn()) {
        let block = &self.pieces[b].0;
        let mut before_slots = [0u64; WRITER_SLOTS];
        // (An end, should somebody never stop: then he is the last one to copy.)
        for _ in 0..1000 {
            let before = block.load(Acquire);
            let n_before = self.writer_count.load(Acquire).min(WRITER_SLOTS);
            for (dst, slot) in before_slots[..n_before].iter_mut().zip(&self.writers[..n_before]) {
                *dst = slot.state.load(Acquire);
            }
            copy();
            // What was copied is there before it is looked: a load does not wait for the stores in front of it.
            // SAFETY: every x86-64 processor has it.
            unsafe { std::arch::x86_64::_mm_mfence() };
            let slots_ok = self.writer_count.load(Acquire).min(WRITER_SLOTS) == n_before
                && before_slots[..n_before]
                    .iter()
                    .zip(&self.writers[..n_before])
                    .all(|(&bs, slot)| !slot_may_overlap_block(bs, slot.state.load(Acquire), b));
            if block.load(Acquire) == before && slots_ok {
                break;
            }
            self.again.fetch_add(1, Relaxed);
        }
    }

    /// `copy` copies some bytes at a place in here.
    fn whole(&self, at: usize, bytes: usize, copy: impl Fn(usize, usize)) {
        let Some((off, n)) = self.inside(at, bytes) else { return };
        let began = Instant::now();
        let mut from = off;
        while from < off + n {
            let b = from / BLOCK;
            let to = ((b + 1) * BLOCK).min(off + n);
            self.copy_block_checked(b, || copy(from, to - from));
            from = to;
        }
        self.said(n, Some(began));
    }

    /// The part of a stretch that is in here: where it begins, and its bytes.
    fn inside(&self, at: usize, bytes: usize) -> Option<(usize, usize)> {
        let (from, to) = (at.max(self.own), at.saturating_add(bytes).min(self.own + self.len));
        (from < to).then(|| (from - self.own, to - from))
    }

    /// # Safety
    /// `n` bytes at `off` are in here.
    unsafe fn copy(&self, off: usize, n: usize) {
        let from = (self.own + off) as *const u8;
        // SAFETY: the caller's; a part that is told of is mapped for good.
        self.pieces_of(off, n, |at, card, n| unsafe { send((self.own + at) as *const u8, card as *mut u8, n) });
        if let Some(w) = &self.watch {
            // SAFETY: as above.
            unsafe { std::ptr::copy_nonoverlapping(from, w.shadow().as_mut_ptr().add(off), n) };
        }
    }

    /// # Safety
    /// `n` bytes at `off` are in here; caller issues `_mm_mfence()` / `wc_fence()` afterwards.
    unsafe fn copy_nofence(&self, off: usize, n: usize) {
        let from = (self.own + off) as *const u8;
        // SAFETY: the caller's; a part that is told of is mapped for good.
        self.pieces_of(off, n, |at, card, n| unsafe { send_wc_nofence((self.own + at) as *const u8, card as *mut u8, n) });
        if let Some(w) = &self.watch {
            // SAFETY: as above.
            unsafe { std::ptr::copy_nonoverlapping(from, w.shadow().as_mut_ptr().add(off), n) };
        }
    }

    /// # Safety
    /// `n` bytes at `off` are in here; caller issues a `SeqCst` atomic RMW (`LOCK XCHG`) afterwards.
    unsafe fn copy_slot_nofence(&self, off: usize, n: usize) {
        let from = (self.own + off) as *const u8;
        // SAFETY: the caller's; a part that is told of is mapped for good.
        self.pieces_of(off, n, |at, card, n| unsafe { send_wc_slot_nofence((self.own + at) as *const u8, card as *mut u8, n) });
        if let Some(w) = &self.watch {
            // SAFETY: as above.
            unsafe { std::ptr::copy_nonoverlapping(from, w.shadow().as_mut_ptr().add(off), n) };
        }
    }

    fn said(&self, n: usize, began: Option<Instant>) {
        self.sent[sent_shard()].0.fetch_add(ONE + n as u64, Relaxed);
        if let Some(began) = began {
            self.large.fetch_add(n as u64, Relaxed);
            self.ns.fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
        }
    }

    /// The pages of 4 KiB with bytes that are others now than the engine last said, with a mark of what is in them.
    fn open(&self, w: &Watch) -> Vec<(usize, u64)> {
        let shadow = w.shadow();
        // SAFETY: mapped for as long as this lives; that others write to it meanwhile is what is looked for.
        let own = unsafe { std::slice::from_raw_parts(self.own as *const u8, self.len) };
        let pages = own.chunks(PAGE).zip(shadow.chunks(PAGE)).enumerate().filter(|(_, (a, b))| a != b);
        pages
            .map(|(i, (a, _))| {
                let mut mark = DefaultHasher::new();
                mark.write(a);
                (i * PAGE, mark.finish())
            })
            .collect()
    }

    /// Looks at all of it, for [`Self::forgotten`] some frames later. (There are such pages at any time: what the engine is writing for the
    /// next frame.)
    pub(crate) fn look(&self) {
        if let Some(w) = &self.watch {
            let now = self.open(w);
            *w.open.lock().unwrap_or_else(|e| e.into_inner()) = now;
        }
    }

    /// Stretches (address, length) of pages that hold what they held when last looked at, and the engine still did not say so.
    pub(crate) fn forgotten(&self) -> Vec<(usize, usize)> {
        let Some(w) = &self.watch else { return Vec::new() };
        let before: HashMap<_, _> = std::mem::take(&mut *w.open.lock().unwrap_or_else(|e| e.into_inner())).into_iter().collect();
        let mut all: Vec<(usize, usize)> = Vec::new();
        for (at, _) in self.open(w).into_iter().filter(|(at, mark)| before.get(at) == Some(mark)) {
            match all.last_mut() {
                Some((from, len)) if *from + *len == self.own + at => *len += PAGE,
                _ => all.push((self.own + at, PAGE)),
            }
        }
        all
    }

    /// Whether what the engine never said is looked for.
    pub(crate) fn watched(&self) -> bool {
        self.watch.is_some()
    }

    /// The bytes of a stretch of memory that are others now than the engine last said; what lies less than two lines apart is one.
    pub(crate) fn unsaid_of(&self, at: usize, bytes: usize) -> Vec<Unsaid> {
        let (from, to) = (at.max(self.own), at.saturating_add(bytes).min(self.own + self.len));
        let Some(w) = self.watch.as_ref().filter(|_| from < to) else { return Vec::new() };
        let shadow = w.shadow();
        // SAFETY: as in [`Self::open`].
        let own = unsafe { std::slice::from_raw_parts(from as *const u8, to - from) };
        let mut all: Vec<Unsaid> = Vec::new();
        for (i, _) in own.iter().zip(&shadow[from - self.own..to - self.own]).enumerate().filter(|(_, (a, b))| a != b) {
            match all.last_mut() {
                Some((first, len, n)) if from + i < *first + *len + 2 * LINE => (*len, *n) = (from + i + 1 - *first, *n + 1),
                _ => all.push((from + i, 1, 1)),
            }
        }
        all
    }

    /// The place in the engine's code said it is done with some bytes, if that is looked for.
    pub(crate) fn said_by(&self, by: impl FnOnce() -> usize, bytes: usize) {
        if let Some(w) = &self.watch {
            let by = by();
            let mut who = w.who.lock().unwrap_or_else(|e| e.into_inner());
            let (n, sum) = who.entry(by).or_default();
            (*n, *sum) = (*n + 1, *sum + bytes as u64);
        }
    }

    /// Who said so since the last time, the most bytes first: place in the code, how often, and of how many bytes.
    pub(crate) fn who(&self) -> Vec<(usize, u64, u64)> {
        let Some(w) = &self.watch else { return Vec::new() };
        let who = std::mem::take(&mut *w.who.lock().unwrap_or_else(|e| e.into_inner()));
        let mut all: Vec<_> = who.into_iter().map(|(by, (n, bytes))| (by, n, bytes)).collect();
        all.sort_by_key(|(_, _, bytes)| std::cmp::Reverse(*bytes));
        all
    }

    /// Its bytes.
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// For the log.
    pub(crate) fn line(&self) -> String {
        let mut count = 0u64;
        let mut bytes = 0u64;
        for shard in self.sent.iter() {
            let v = shard.0.swap(0, Relaxed);
            count += v / ONE;
            bytes += v % ONE;
        }
        let active_writers = self.writer_count.load(Acquire).min(WRITER_SLOTS);
        let mut slot_count = 0u64;
        if active_writers > 0 {
            let mut total_s = 0u64;
            let mut total_b = 0u64;
            for slot in &self.writers[..active_writers] {
                total_s = total_s.wrapping_add(slot.stretches.load(Relaxed));
                total_b = total_b.wrapping_add(slot.bytes.load(Relaxed));
            }
            let mut prev = self.writers_reported.lock().unwrap_or_else(|e| e.into_inner());
            let ds = total_s.wrapping_sub(prev.0);
            let db = total_b.wrapping_sub(prev.1);
            *prev = (total_s, total_b);
            slot_count = ds;
            count += ds;
            bytes += db;
        }
        let [large, ns, again, l_checked, l_dirty, l_full, w_checked, w_dirty, w_pages, w_full, w_passes, w_ns] = [
            &self.large,
            &self.ns,
            &self.again,
            &self.lasting_checked,
            &self.lasting_dirty,
            &self.lasting_full,
            &self.watch_checked,
            &self.watch_dirty,
            &self.watch_pages,
            &self.watch_full,
            &self.watch_passes,
            &self.watch_ns,
        ]
        .map(|c| c.swap(0, Relaxed));
        let mut s = format!(
            "{count} stretches the engine was done with since the last line ({} MiB) copied there, the large ones ({} MiB) in {:.1} ms, {again} blocks of them \
             again because somebody was at work there",
            bytes >> 20,
            large >> 20,
            ns as f64 / 1e6
        );
        if l_checked > 0 {
            use std::fmt::Write;
            let _ = write!(s, "; lasting diff {}/{} MiB ({l_full} full blocks)", l_dirty >> 20, l_checked >> 20);
        }
        if w_checked > 0 {
            use std::fmt::Write;
            // (A page it names is one fault of the thread that wrote it first.)
            let _ = write!(
                s,
                "; lasting watch {}/{} MiB ({w_pages} pages in {w_passes} passes that asked, {:.1} ms; {w_full} full)",
                w_dirty >> 20,
                w_checked >> 20,
                w_ns as f64 / 1e6
            );
        }
        if let Some(parts) = &self.parts {
            use std::fmt::Write;
            let there = parts.iter().filter(|p| p.load(Relaxed) != 0).count();
            let _ = write!(s, "; {there} of the copy's {} parts of 1 MiB have memory, {} were never needed (XIAOHU_NATIVE_SPARSE_FRAMES_COPY=1)", parts.len(), parts.len() - there);
        }
        if slot_count > 0 {
            use std::fmt::Write;
            let _ = write!(s, "; {slot_count} via isolated slots (XIAOHU_NATIVE_PC_CACHED_SLOTS=1)");
        }
        s
    }
}

/// Copies into memory of the card's that the processor writes without trailing `_mm_sfence()` (caller must fence).
///
/// # Safety
/// Both are `bytes` long and do not overlap.
unsafe fn send_wc_nofence(from: *const u8, to: *mut u8, bytes: usize) {
    let head = (to as usize).wrapping_neg() % LINE;
    let head = head.min(bytes);
    let lines = (bytes - head) / LINE * LINE;
    let tail = bytes - head - lines;
    // SAFETY: the caller's; the parts lie one behind the other. (The game itself needs a processor with AVX2.)
    unsafe {
        if head != 0 {
            std::ptr::copy_nonoverlapping(from, to, head);
        }
        if lines != 0 {
            lines_of(from.add(head), to.add(head), lines);
        }
        if tail != 0 {
            std::ptr::copy_nonoverlapping(from.add(head + lines), to.add(head + lines), tail);
        }
    }
}

/// As [`send_wc_nofence`], merging sub-line stretches (`lines == 0`) into a single copy.
///
/// # Safety
/// Both are `bytes` long and do not overlap.
unsafe fn send_wc_slot_nofence(from: *const u8, to: *mut u8, bytes: usize) {
    let head = ((to as usize).wrapping_neg() % LINE).min(bytes);
    let lines = (bytes - head) / LINE * LINE;
    // SAFETY: the caller's; the parts lie one behind the other.
    unsafe {
        if lines == 0 {
            if bytes != 0 {
                std::ptr::copy_nonoverlapping(from, to, bytes);
            }
            return;
        }
        if head != 0 {
            std::ptr::copy_nonoverlapping(from, to, head);
        }
        lines_of(from.add(head), to.add(head), lines);
        let tail = bytes - head - lines;
        if tail != 0 {
            std::ptr::copy_nonoverlapping(from.add(head + lines), to.add(head + lines), tail);
        }
    }
}

/// Copies into memory of the card's that the processor writes: whole lines past the caches, as that memory takes them best.
/// Works for any relative alignment between `from` and `to` (streaming stores stay aligned to `to`).
///
/// # Safety
/// Both are `bytes` long and do not overlap.
pub(super) unsafe fn send_wc(from: *const u8, to: *mut u8, bytes: usize) {
    // SAFETY: caller's contract.
    unsafe {
        send_wc_nofence(from, to, bytes);
        wc_fence();
    }
}

/// # Safety
/// As [`send_wc`].
unsafe fn send(from: *const u8, to: *mut u8, bytes: usize) {
    unsafe { send_wc(from, to, bytes) };
}

/// # Safety
/// As [`send_wc`], with `to` aligned to [`LINE`] and `bytes` a multiple of [`LINE`].
#[target_feature(enable = "avx")]
unsafe fn lines_of(from: *const u8, to: *mut u8, bytes: usize) {
    use std::arch::x86_64::{_mm256_loadu_si256, _mm256_stream_si256};
    for at in (0..bytes).step_by(LINE) {
        // SAFETY: the caller's.
        unsafe {
            let (a, b) = (_mm256_loadu_si256(from.add(at).cast()), _mm256_loadu_si256(from.add(at + 32).cast()));
            _mm256_stream_si256(to.add(at).cast(), a);
            _mm256_stream_si256(to.add(at + 32).cast(), b);
        }
    }
}

/// Flushes preceding non-temporal / write-combined stores once after a batch of [`diff_copy_wc`] calls.
#[inline]
pub(super) fn wc_fence() {
    // SAFETY: always valid on x86-64.
    unsafe { std::arch::x86_64::_mm_sfence() };
}

/// Compares `from` against CPU `shadow` in 64-byte lines aligned to `to`, streaming changed lines to write-combined `to`
/// (or all lines when `skip_clean` is false, while still counting changed bytes) and updating `shadow`.
/// When `fence` is false, the caller must call [`wc_fence`] once after the last granule if bytes were written.
/// Returns the number of bytes that differed from `shadow`.
///
/// # Safety
/// `from`, `to`, and `shadow` are valid for `bytes`, do not overlap, and `from`/`shadow` are readable and `shadow`/`to` writable.
pub(super) unsafe fn diff_copy_wc(from: *const u8, to: *mut u8, shadow: *mut u8, bytes: usize, skip_clean: bool, fence: bool) -> usize {
    let head = ((to as usize).wrapping_neg() % LINE).min(bytes);
    let lines = (bytes - head) / LINE * LINE;
    let tail = bytes - head - lines;
    let mut dirty = 0usize;
    // SAFETY: caller guarantees disjoint valid slices.
    unsafe {
        if head != 0 {
            let changed = std::slice::from_raw_parts(from, head) != std::slice::from_raw_parts(shadow, head);
            if changed {
                dirty += head;
                std::ptr::copy_nonoverlapping(from, shadow, head);
            }
            if changed || !skip_clean {
                std::ptr::copy_nonoverlapping(from, to, head);
            }
        }
        if lines != 0 {
            if std::arch::is_x86_feature_detected!("avx2") {
                dirty += diff_lines_of(from.add(head), to.add(head), shadow.add(head), lines, skip_clean);
            } else {
                dirty += diff_lines_scalar(from.add(head), to.add(head), shadow.add(head), lines, skip_clean);
            }
        }
        if tail != 0 {
            let off = head + lines;
            let changed = std::slice::from_raw_parts(from.add(off), tail) != std::slice::from_raw_parts(shadow.add(off), tail);
            if changed {
                dirty += tail;
                std::ptr::copy_nonoverlapping(from.add(off), shadow.add(off), tail);
            }
            if changed || !skip_clean {
                std::ptr::copy_nonoverlapping(from.add(off), to.add(off), tail);
            }
        }
        if fence && (dirty != 0 || !skip_clean) {
            std::arch::x86_64::_mm_sfence();
        }
    }
    dirty
}

/// # Safety
/// As [`diff_copy_wc`], with `to` aligned to [`LINE`] and `bytes` a multiple of [`LINE`].
#[target_feature(enable = "avx2")]
unsafe fn diff_lines_of(from: *const u8, to: *mut u8, shadow: *mut u8, bytes: usize, skip_clean: bool) -> usize {
    use std::arch::x86_64::{_mm256_loadu_si256, _mm256_or_si256, _mm256_storeu_si256, _mm256_stream_si256, _mm256_testz_si256, _mm256_xor_si256};
    let mut dirty = 0usize;
    let mut at = 0usize;
    if skip_clean {
        // Fast 256-byte (4x64 B) skip loop: one branch and one PTEST per 256 bytes on clean regions.
        while at + 4 * LINE <= bytes {
            // SAFETY: caller's bounds and alignment.
            unsafe {
                let d0 = _mm256_or_si256(
                    _mm256_xor_si256(_mm256_loadu_si256(from.add(at).cast()), _mm256_loadu_si256(shadow.add(at).cast())),
                    _mm256_xor_si256(_mm256_loadu_si256(from.add(at + 32).cast()), _mm256_loadu_si256(shadow.add(at + 32).cast())),
                );
                let d1 = _mm256_or_si256(
                    _mm256_xor_si256(_mm256_loadu_si256(from.add(at + 64).cast()), _mm256_loadu_si256(shadow.add(at + 64).cast())),
                    _mm256_xor_si256(_mm256_loadu_si256(from.add(at + 96).cast()), _mm256_loadu_si256(shadow.add(at + 96).cast())),
                );
                let d2 = _mm256_or_si256(
                    _mm256_xor_si256(_mm256_loadu_si256(from.add(at + 128).cast()), _mm256_loadu_si256(shadow.add(at + 128).cast())),
                    _mm256_xor_si256(_mm256_loadu_si256(from.add(at + 160).cast()), _mm256_loadu_si256(shadow.add(at + 160).cast())),
                );
                let d3 = _mm256_or_si256(
                    _mm256_xor_si256(_mm256_loadu_si256(from.add(at + 192).cast()), _mm256_loadu_si256(shadow.add(at + 192).cast())),
                    _mm256_xor_si256(_mm256_loadu_si256(from.add(at + 224).cast()), _mm256_loadu_si256(shadow.add(at + 224).cast())),
                );
                let any = _mm256_or_si256(_mm256_or_si256(d0, d1), _mm256_or_si256(d2, d3));
                if _mm256_testz_si256(any, any) == 0 {
                    for k in 0..4 {
                        let o = at + k * LINE;
                        let fa = _mm256_loadu_si256(from.add(o).cast());
                        let fb = _mm256_loadu_si256(from.add(o + 32).cast());
                        let sa = _mm256_loadu_si256(shadow.add(o).cast());
                        let sb = _mm256_loadu_si256(shadow.add(o + 32).cast());
                        let d = _mm256_or_si256(_mm256_xor_si256(fa, sa), _mm256_xor_si256(fb, sb));
                        if _mm256_testz_si256(d, d) == 0 {
                            dirty += LINE;
                            _mm256_storeu_si256(shadow.add(o).cast(), fa);
                            _mm256_storeu_si256(shadow.add(o + 32).cast(), fb);
                            _mm256_stream_si256(to.add(o).cast(), fa);
                            _mm256_stream_si256(to.add(o + 32).cast(), fb);
                        }
                    }
                }
            }
            at += 4 * LINE;
        }
    }
    while at < bytes {
        // SAFETY: caller's bounds and alignment.
        unsafe {
            let fa = _mm256_loadu_si256(from.add(at).cast());
            let fb = _mm256_loadu_si256(from.add(at + 32).cast());
            let sa = _mm256_loadu_si256(shadow.add(at).cast());
            let sb = _mm256_loadu_si256(shadow.add(at + 32).cast());
            let diff = _mm256_or_si256(_mm256_xor_si256(fa, sa), _mm256_xor_si256(fb, sb));
            let changed = _mm256_testz_si256(diff, diff) == 0;
            if changed {
                dirty += LINE;
                _mm256_storeu_si256(shadow.add(at).cast(), fa);
                _mm256_storeu_si256(shadow.add(at + 32).cast(), fb);
            }
            if changed || !skip_clean {
                _mm256_stream_si256(to.add(at).cast(), fa);
                _mm256_stream_si256(to.add(at + 32).cast(), fb);
            }
        }
        at += LINE;
    }
    dirty
}

/// Scalar fallback when AVX2 is unavailable.
///
/// # Safety
/// As [`diff_lines_of`].
unsafe fn diff_lines_scalar(from: *const u8, to: *mut u8, shadow: *mut u8, bytes: usize, skip_clean: bool) -> usize {
    let mut dirty = 0usize;
    for at in (0..bytes).step_by(LINE) {
        // SAFETY: caller's bounds.
        unsafe {
            let f = std::slice::from_raw_parts(from.add(at), LINE);
            let s = std::slice::from_raw_parts_mut(shadow.add(at), LINE);
            let changed = f != s;
            if changed {
                dirty += LINE;
                s.copy_from_slice(f);
            }
            if changed || !skip_clean {
                std::ptr::copy_nonoverlapping(from.add(at), to.add(at), LINE);
            }
        }
    }
    dirty
}

#[cfg(test)]
mod tests {
    use super::*;

    #[repr(align(64))]
    struct Memory([u8; 1 << 14]);

    #[test]
    fn exactly_what_the_engine_names_is_copied() {
        let (mut own, mut card) = (Box::new(Memory([0; 1 << 14])), Box::new(Memory([0; 1 << 14])));
        own.0.iter_mut().enumerate().for_each(|(i, b)| *b = (i * 7 % 251 + 1) as u8);
        let at = own.0.as_ptr() as usize;
        // The memory in here begins a line into the test's and ends a line before its end.
        let (from, len) = (at + LINE, own.0.len() - 2 * LINE);
        // SAFETY: the test's memory, which outlives it.
        let mut c = unsafe { Cached::new(from, card.0.as_mut_ptr() as usize + LINE, len) };
        c.watch = Some(Watch::new(len));
        let mut must = vec![0u8; own.0.len()];
        // Within a line, over the edge of one, whole ones, many with a piece at both ends, and nothing.
        for (off, n) in [(70, 5), (190, 10), (256, 128), (1001, 3333), (5000, 0)] {
            // SAFETY: as above.
            assert_eq!(unsafe { c.written_back(at + off, n) }, n != 0);
            must[off..off + n].copy_from_slice(&own.0[off..off + n]);
            assert!(card.0[..] == must[..], "{off}+{n}");
        }
        // What begins before the memory or ends behind it: the part inside. What lies outside: nothing.
        let end = own.0.len();
        for (off, n, inside) in [(0, 80, LINE..80), (end - 100, 100, end - 100..end - LINE), (0, LINE, 0..0), (end - LINE, 64, 0..0)] {
            // SAFETY: as above.
            assert_eq!(unsafe { c.written_back(at + off, n) }, !inside.is_empty());
            must[inside.clone()].copy_from_slice(&own.0[inside]);
            assert!(card.0[..] == must[..], "{off}+{n}");
        }
        let line = c.line();
        assert!(line.starts_with("6 stretches the engine was done with since the last line (0 MiB)"), "{line}");
        assert!(c.line().starts_with("0 stretches"));
        // Everything said: nothing is missing. A byte written and not said: its page is.
        // SAFETY: as above.
        unsafe { c.written_back(from, len) };
        c.look();
        assert_eq!((c.forgotten(), c.unsaid_of(from, len)), (vec![], vec![]));
        for i in [5000, 5007, 5200] {
            own.0[LINE + i] ^= 1;
        }
        assert_eq!(c.unsaid_of(from, len), vec![(from + 5000, 8, 2), (from + 5200, 1, 1)]);
        assert_eq!((c.unsaid_of(from + 4990, 10), c.unsaid_of(from + 5001, 100)), (vec![], vec![(from + 5007, 1, 1)]));
        // Two pages with something new, one of which goes on changing: the other was forgotten.
        own.0[LINE + 9000] ^= 1;
        c.look();
        own.0[LINE + 9001] ^= 1;
        assert_eq!((c.forgotten(), c.forgotten()), (vec![(from + 4096, 4096)], vec![]));
        // Who said what, once.
        [(7, 100), (9, 5000), (7, 200)].into_iter().for_each(|(by, n)| c.said_by(|| by, n));
        assert_eq!((c.who(), c.who()), (vec![(9, 1, 5000), (7, 2, 300)], vec![]));
    }

    /// Somebody changes a word and is done with it between the moment a block is read and the one it is written to the card.
    #[test]
    fn the_newest_bytes_stay_whoever_copies_last() {
        const LEN: usize = 3 * BLOCK + 4096;
        let room = || vec![0u64; LEN / 8 + 8];
        let (own, card) = (room(), room());
        let line = |v: &[u64]| (v.as_ptr() as usize).next_multiple_of(LINE);
        let (from, to) = (line(&own), line(&card));
        // SAFETY: the test's memory, which outlives it.
        let c = unsafe { Cached::new(from, to, LEN) };
        let words = |at: usize| (0..LEN / 4).map(move |i| unsafe { ((at + 4 * i) as *const u32).read_volatile() });
        let word = |off: usize, value: u32| unsafe { ((from + off) as *mut u32).write_volatile(value) };
        let blocks = Mutex::new(Vec::new());
        // SAFETY: as above, for all of these; nobody but this thread is there.
        c.whole(from, LEN, |off, n| unsafe {
            let read = std::slice::from_raw_parts((from + off) as *const u8, n).to_vec();
            let mut blocks = blocks.lock().unwrap();
            blocks.push(off / BLOCK);
            match blocks[..] {
                // In the block at work: twice, so that it is copied three times. In one that comes later, and in one that is over.
                [0] | [0, 0] => (word(8, 5 + blocks.len() as u32), c.written_back(from + 8, 4)),
                [0, 0, 0] => (word(BLOCK + 8, 8), c.written_back(from + BLOCK + 8, 4)),
                [0, 0, 0, 1] => (word(12, 9), c.written_back(from + 12, 4)),
                _ => ((), true),
            };
            std::ptr::copy_nonoverlapping(read.as_ptr(), (to + off) as *mut u8, n);
        });
        assert_eq!(*blocks.lock().unwrap(), [0, 0, 0, 1, 2, 3]);
        assert_eq!(words(to).take(4).collect::<Vec<_>>(), [0, 0, 7, 9]);
        assert!(words(from).eq(words(to)), "old bytes over new ones");
        let line = c.line();
        assert!(line.starts_with("5 stretches") && line.contains(", 2 blocks of them again"), "{line}");
        // A stretch within: just that.
        // SAFETY: as above.
        unsafe {
            (0..LEN / 4).for_each(|i| ((from + 4 * i) as *mut u32).write(77));
            c.written_back_whole(from + BLOCK - 100, BLOCK + 200);
        }
        let there: Vec<_> = words(to).enumerate().filter(|(_, w)| *w == 77).map(|(i, _)| i).collect();
        assert_eq!((there[0], there.len(), there.len() > 0), ((BLOCK - 100) / 4, (BLOCK + 200) / 4, true));
        assert_eq!(there[there.len() - 1], (2 * BLOCK + 100) / 4 - 1);
    }

    /// A copy whose memory comes part by part: nothing goes where there is none, and what goes lies where its part is.
    #[test]
    fn a_copy_in_parts_takes_bytes_only_where_a_part_has_memory() {
        const LEN: usize = 2 * PART + 3 * BLOCK;
        let room = |bytes: usize| vec![0u64; bytes / 8 + 8];
        let own = room(LEN);
        let line = |v: &[u64]| (v.as_ptr() as usize).next_multiple_of(LINE);
        let from = line(&own);
        // SAFETY: the test's memory, which outlives it; nobody else writes it.
        unsafe { (0..LEN).for_each(|i| ((from + i) as *mut u8).write((i % 249 + 1) as u8)) };
        // SAFETY: as above. One in one piece lacks nothing; the other has no place yet.
        let (whole, c) = unsafe { (Cached::new(from, from, LEN), Cached::new(from, 0, LEN).in_parts()) };
        assert!(!whole.lacks(from, LEN) && whole.wanting(from, LEN, BLOCK).is_empty());
        assert!(c.lacks(from, 1) && c.lacks(from + LEN - 1, 1) && !c.lacks(from + LEN, 64) && !c.lacks(from - 64, 64) && !c.lacks(from, 0));
        // All three, the last one short; a stretch within the second and third: those; in granules of 64 KiB.
        assert_eq!(c.wanting(from - 100, LEN + 200, BLOCK), [(0, 16), (1, 16), (2, 3)]);
        assert_eq!(c.wanting(from + PART + 5, PART, BLOCK), [(1, 16), (2, 3)]);
        // Nothing has memory: nothing is written anywhere (at address 0 it would be), and the stretch still counts as said.
        // SAFETY: as above.
        unsafe {
            assert!(c.written_back(from + 100, 3 * BLOCK));
            c.written_back_whole(from, LEN);
            c.written_back_lasting(from, LEN);
        }
        // The second part gets memory, and the third. The first has none.
        let (second, third) = (room(PART), room(3 * BLOCK));
        c.part_is_at(1, line(&second));
        assert_eq!(c.wanting(from, LEN, BLOCK), [(0, 16), (2, 3)]);
        c.part_is_at(2, line(&third));
        assert!(c.lacks(from + PART - 1, 2) && !c.lacks(from + PART, LEN) && c.wanting(from + PART, LEN, BLOCK).is_empty());
        // SAFETY: the test's memory.
        let seen = |at: usize, n: usize| unsafe { std::slice::from_raw_parts(at as *const u8, n) }.to_vec();
        // A stretch over the seam of the first two parts: only what lies in the second arrives, at its beginning.
        // SAFETY: as above.
        unsafe { c.written_back(from + PART - 300, 1000) };
        assert!(seen(line(&second), 700) == seen(from + PART, 700) && seen(line(&second) + 700, PART - 700).iter().all(|&b| b == 0));
        // One over the seam of the second and the third, by each way of copying: each piece in its own part.
        for way in 0..3 {
            let (at, n) = (2 * PART - 4096 - way * 64, 8192 + way * 200);
            // SAFETY: as above.
            unsafe {
                match way {
                    0 => _ = c.written_back(from + at, n),
                    1 => c.written_back_whole(from + at, n),
                    _ => c.written_back_lasting(from + at, n),
                }
            }
            let in_second = 2 * PART - at;
            assert!(seen(line(&second) + at - PART, in_second) == seen(from + at, in_second), "way {way}");
            assert!(seen(line(&third), n - in_second) == seen(from + 2 * PART, n - in_second), "way {way}");
        }
        // All of it: the two parts are whole, and the line says how many have memory.
        // SAFETY: as above.
        unsafe { c.written_back_whole(from, LEN) };
        assert!(seen(line(&second), PART) == seen(from + PART, PART) && seen(line(&third), 3 * BLOCK) == seen(from + 2 * PART, 3 * BLOCK));
        let said = c.line();
        assert!(said.contains("; 2 of the copy's 3 parts of 1 MiB have memory, 1 were never needed"), "{said}");
    }

    #[test]
    fn send_wc_handles_unaligned_source_and_dest_offsets() {
        let src = Box::new(Memory([0; 1 << 14]));
        let mut dst = Box::new(Memory([0xaa; 1 << 14]));
        let mut src_bytes = src.0;
        for (i, b) in src_bytes.iter_mut().enumerate() {
            *b = (i.wrapping_mul(37) ^ (i >> 3)) as u8;
        }
        for &(so, doff, len) in &[(0, 0, 0), (1, 13, 17), (5, 32, 64), (7, 1, 255), (19, 3, 256), (3, 17, 513), (63, 61, 1024), (0, 64, 4096)] {
            dst.0.fill(0xaa);
            // SAFETY: disjoint heap buffers within `1 << 14`.
            unsafe { send_wc(src_bytes.as_ptr().add(so), dst.0.as_mut_ptr().add(doff), len) };
            assert!(dst.0[..doff].iter().all(|&b| b == 0xaa), "clobbered before dst ({so},{doff},{len})");
            assert_eq!(&dst.0[doff..doff + len], &src_bytes[so..so + len], "mismatch ({so},{doff},{len})");
            assert!(dst.0[doff + len..].iter().all(|&b| b == 0xaa), "clobbered after dst ({so},{doff},{len})");
        }
    }

    #[test]
    fn sharded_sent_sums_across_threads() {
        let (own, mut card) = (Box::new(Memory([0x11; 1 << 14])), Box::new(Memory([0; 1 << 14])));
        // SAFETY: aligned disjoint test buffers.
        let c = std::sync::Arc::new(unsafe { Cached::new(own.0.as_ptr() as usize, card.0.as_mut_ptr() as usize, 1 << 14) });
        let base = own.0.as_ptr() as usize;
        let handles: Vec<_> = (0..4)
            .map(|t| {
                let c = c.clone();
                std::thread::spawn(move || {
                    for i in 0..25 {
                        // SAFETY: disjoint 64-byte slices inside `own`.
                        unsafe { c.written_back(base + (t * 25 + i) * 64, 64) };
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let line = c.line();
        assert!(line.starts_with("100 stretches "), "{line}");
        assert!(c.line().starts_with("0 stretches "));
    }

    #[test]
    fn diff_copy_wc_writes_only_changed_lines_and_handles_probe_mode() {
        let mut src = vec![0x22u8; 4096];
        let mut shadow = vec![0x22u8; 4096];
        let mut dst = vec![0x99u8; 4096];
        // Clean pass with skip_clean=true must touch zero bytes of dst.
        // SAFETY: disjoint heap buffers.
        let d0 = unsafe { diff_copy_wc(src.as_ptr().add(3), dst.as_mut_ptr().add(13), shadow.as_mut_ptr().add(7), 1024, true, true) };
        assert_eq!(d0, 0);
        assert!(dst.iter().all(|&b| b == 0x99));
        // Mutate one byte in head, one in middle aligned line, one in tail.
        src[5] = 0x77;
        src[3 + 300] = 0x55;
        src[3 + 1023] = 0x33;
        let d1 = unsafe { diff_copy_wc(src.as_ptr().add(3), dst.as_mut_ptr().add(13), shadow.as_mut_ptr().add(7), 1024, true, false) };
        wc_fence();
        assert!(d1 > 0 && d1 < 1024, "dirty={d1}");
        assert_eq!(dst[13 + 2], 0x77);
        assert_eq!(dst[13 + 300], 0x55);
        assert_eq!(dst[13 + 1023], 0x33);
        assert_eq!(shadow[7 + 300], 0x55);
        assert_eq!(dst[13 + 700], 0x99, "clean line should remain untouched");
        // Probe mode (skip_clean=false) reports 0 dirty bytes now, yet writes all bytes to dst.
        let d2 = unsafe { diff_copy_wc(src.as_ptr().add(3), dst.as_mut_ptr().add(13), shadow.as_mut_ptr().add(7), 1024, false, true) };
        assert_eq!(d2, 0);
        assert_eq!(&dst[13..13 + 1024], &src[3..3 + 1024]);
    }

    #[test]
    fn what_threads_are_done_with_while_unchanged_lines_are_left_out_is_there_in_the_end() {
        const LEN: usize = 2 * BLOCK;
        const THREADS: usize = 4;
        let room = || vec![0u64; LEN / 8 + 8];
        let (own, card) = (room(), room());
        let line = |v: &[u64]| (v.as_ptr() as usize).next_multiple_of(LINE);
        let (from, to) = (line(&own), line(&card));
        // SAFETY: the test's memory, which outlives it.
        let c = unsafe { Cached::new(from, to, LEN) };
        for round in 0..40u32 {
            let working = AtomicUsize::new(THREADS);
            std::thread::scope(|s| {
                for thread in 0..THREADS {
                    let (c, working) = (&c, &working);
                    s.spawn(move || {
                        // Words of its own, next to the others' in the same lines; few values, so that old ones come again.
                        for n in 0..3000u32 {
                            let word = (n.wrapping_mul(2654435761) >> 8) as usize % (LEN / 4 / THREADS) * THREADS + thread;
                            // SAFETY: as above; nobody else writes to this word.
                            unsafe {
                                ((from + 4 * word) as *mut u32).write_volatile((n + round) % 3);
                                c.written_back(from + 4 * word, 4);
                            }
                        }
                        working.fetch_sub(1, SeqCst);
                    });
                }
                while working.load(SeqCst) != 0 {
                    // SAFETY: as above.
                    unsafe { c.written_back_lasting_with(from, LEN, true) };
                }
            });
            // SAFETY: as above; nobody writes any more. Before another call: all were said.
            let [a, b] = [from, to].map(|at| unsafe { std::slice::from_raw_parts(at as *const u8, LEN) });
            assert!(a == b, "round {round}: old bytes over new ones");
        }
    }

    #[test]
    fn written_back_lasting_skips_clean_and_resyncs_after_written_back() {
        const LEN: usize = 2 * BLOCK + 4096;
        let room = || vec![0u64; LEN / 8 + 8];
        let (mut own, mut card) = (room(), room());
        let line = |v: &[u64]| (v.as_ptr() as usize).next_multiple_of(LINE);
        let (from, to) = (line(&own), line(&card));
        let own_slice = |s: &mut [u64]| unsafe { std::slice::from_raw_parts_mut(line(s) as *mut u8, LEN) };
        let card_slice = |s: &mut [u64]| unsafe { std::slice::from_raw_parts_mut(line(s) as *mut u8, LEN) };
        for (i, b) in own_slice(&mut own).iter_mut().enumerate() {
            *b = (i.wrapping_mul(13) ^ (i >> 5)) as u8;
        }
        card_slice(&mut card).fill(0xee);
        // SAFETY: aligned disjoint test buffers.
        let c = unsafe { Cached::new(from, to, LEN) };
        // First call: all 3 blocks unsynced -> full sync copies everything.
        unsafe { c.written_back_lasting_with(from, LEN, true) };
        assert_eq!(card_slice(&mut card), own_slice(&mut own));
        assert_eq!(c.lasting_full.load(Relaxed), 3);

        // Poison card in block 1 to prove a clean skip does not rewrite clean lines.
        card_slice(&mut card)[BLOCK + 128] = 0x55;
        own_slice(&mut own)[64] ^= 0xff; // dirty 1 line in block 0
        unsafe { c.written_back_lasting_with(from, LEN, true) };
        assert_eq!(card_slice(&mut card)[64], own_slice(&mut own)[64]);
        assert_eq!(card_slice(&mut card)[BLOCK + 128], 0x55, "clean block 1 should be skipped");
        assert_eq!(c.lasting_full.load(Relaxed), 3, "no extra full blocks on clean pass");

        // Now simulate a worker calling written_back in block 1, then reverting own without calling written_back:
        // bumped version must force a full block re-sync on block 1 so card gets the reverted byte.
        let orig = own_slice(&mut own)[BLOCK + 256];
        own_slice(&mut own)[BLOCK + 256] = orig ^ 0xaa;
        unsafe { assert!(c.written_back(from + BLOCK + 256, 4)) };
        assert_eq!(card_slice(&mut card)[BLOCK + 256], orig ^ 0xaa);
        own_slice(&mut own)[BLOCK + 256] = orig;
        unsafe { c.written_back_lasting_with(from, LEN, true) };
        assert_eq!(card_slice(&mut card)[BLOCK + 256], orig, "version bump must force full resync");
        assert_eq!(card_slice(&mut card)[BLOCK + 128], own_slice(&mut own)[BLOCK + 128]);
        assert_eq!(c.lasting_full.load(Relaxed), 4);
    }

    /// Held off, all of it goes and Windows keeps its marks: let go again, the pass is told every page written since the last one that asked.
    #[test]
    fn lasting_watch_held_off_copies_all_and_misses_nothing_when_let_go() {
        const LEN: usize = 2 * BLOCK;
        let own = alloc_write_watch(LEN);
        let card_buf = vec![0x99u8; LEN + LINE];
        let card = (card_buf.as_ptr() as usize).next_multiple_of(LINE);
        // SAFETY: `own` is `MEM_WRITE_WATCH` and nought, `card` is aligned and outlives `c`; one thread.
        unsafe {
            let c = Cached::new_with_watch(own, card, LEN, true);
            let card_has = |at: usize| *((card + at) as *const u8);
            c.written_back_lasting_as(own, LEN, true);
            // Held off: a page that was written goes with all the others, and so does one of which the card has something else.
            ((own + 3 * PAGE) as *mut u8).write(1);
            ((card + 9 * PAGE) as *mut u8).write(0xee);
            c.written_back_lasting_as(own, LEN, false);
            assert_eq!((card_has(3 * PAGE), card_has(9 * PAGE)), (1, 0));
            // Let go: the pages written since the pass that last asked are both named, the one behind the copy of all too, and no other is touched.
            ((own + 5 * PAGE) as *mut u8).write(2);
            ((card + 3 * PAGE) as *mut u8).write(0xee);
            ((card + 9 * PAGE) as *mut u8).write(0xee);
            c.written_back_lasting_as(own, LEN, true);
            assert_eq!((card_has(3 * PAGE), card_has(5 * PAGE), card_has(9 * PAGE)), (1, 2, 0xee));
            let line = c.line();
            assert!(line.contains("(2 pages in 1 passes that asked") && line.contains("1 full)"), "{line}");
            free_write_watch(own);
        }
    }

    fn alloc_write_watch(len: usize) -> usize {
        use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VIRTUAL_ALLOCATION_TYPE, VirtualAlloc};
        const WRITE_WATCH: VIRTUAL_ALLOCATION_TYPE = VIRTUAL_ALLOCATION_TYPE(0x0020_0000);
        // SAFETY: plain `MEM_WRITE_WATCH` allocation, freed by the test via `free_write_watch`.
        let at = unsafe { VirtualAlloc(None, len, MEM_RESERVE | MEM_COMMIT | WRITE_WATCH, PAGE_READWRITE) } as usize;
        assert_ne!(at, 0);
        at
    }

    unsafe fn free_write_watch(at: usize) {
        use windows::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
        // SAFETY: allocated by `alloc_write_watch` and no longer referenced.
        let _ = unsafe { VirtualFree(at as *mut c_void, 0, MEM_RELEASE) };
    }

    #[test]
    fn written_back_lasting_watch_copies_only_dirty_pages_and_splits_blocks() {
        const LEN: usize = 4 * BLOCK; // 256 KiB (64 pages)
        let own = alloc_write_watch(LEN);
        let card_buf = vec![0x99u8; LEN + LINE];
        let card = (card_buf.as_ptr() as usize).next_multiple_of(LINE);
        // SAFETY: `own` is `MEM_WRITE_WATCH`, `card` is aligned and outlives `c`.
        let c = unsafe { Cached::new_with_watch(own, card, LEN, true) };
        assert!(c.write_watch_active());

        // Unaligned subrange inside `[own, own + LEN)`: starts 128 B into page 2, spans 20 pages + 256 B across a 64 KiB BLOCK edge.
        let sub_off = 2 * PAGE + 128;
        let sub_len = 20 * PAGE + 256;
        let sub_at = own + sub_off;
        unsafe {
            for i in 0..LEN {
                ((own + i) as *mut u8).write((i.wrapping_mul(13) & 0xff) as u8);
            }
            // Initial call: full sync of subrange, nothing outside subrange touched.
            c.written_back_lasting_watch(sub_at, sub_len);
            assert_eq!(std::slice::from_raw_parts((card + sub_off) as *const u8, sub_len), std::slice::from_raw_parts(sub_at as *const u8, sub_len));
            assert!((0..sub_off).all(|i| *((card + i) as *const u8) == 0x99));
            assert!((sub_off + sub_len..LEN).all(|i| *((card + i) as *const u8) == 0x99));

            // Clean pass: write outside subrange only -> 0 dirty pages inside subrange, poisoned clean page untouched.
            ((own + 16) as *mut u32).write(0xdead_beef);
            ((card + sub_off + 5 * PAGE) as *mut u8).write(0xee);
            c.written_back_lasting_watch(sub_at, sub_len);
            assert_eq!(*((card + sub_off + 5 * PAGE) as *const u8), 0xee, "clean page should not be overwritten");

            // Dirty two adjacent pages straddling the 64 KiB BLOCK boundary (pages 15 & 16) plus a distant page near subrange end.
            let p_before = BLOCK - 64;
            let p_after = BLOCK + 64;
            let p_far = sub_off + 19 * PAGE + 100;
            ((own + p_before) as *mut u32).write(0x1122_3344);
            ((own + p_after) as *mut u32).write(0x3344_5566);
            ((own + p_far) as *mut u32).write(0x5566_7788);
            c.written_back_lasting_watch(sub_at, sub_len);
            assert_eq!(*((card + p_before) as *const u32), 0x1122_3344);
            assert_eq!(*((card + p_after) as *const u32), 0x3344_5566);
            assert_eq!(*((card + p_far) as *const u32), 0x5566_7788);
            assert_eq!(*((card + sub_off + 5 * PAGE) as *const u8), 0xee, "still clean page untouched");

            let line = c.line();
            assert!(line.contains("lasting watch ") && line.contains("(3 pages in 2 passes that asked") && line.contains("1 full)"), "{line}");
            free_write_watch(own);
        }
    }

    /// A page written while a pass copies it is either retried immediately (when `written_back` runs) or caught on the next pass (because
    /// `GetWriteWatch` resets before the copy begins).
    #[test]
    fn written_back_lasting_watch_catches_writes_made_mid_copy() {
        const LEN: usize = 2 * BLOCK;
        let own = alloc_write_watch(LEN);
        let card_buf = vec![0u8; LEN + LINE];
        let card = (card_buf.as_ptr() as usize).next_multiple_of(LINE);
        // SAFETY: `own` is `MEM_WRITE_WATCH`, `card` is aligned and outlives `c`.
        let c = unsafe { Cached::new_with_watch(own, card, LEN, true) };
        unsafe { c.written_back_lasting_watch(own, LEN) };

        // Dirty page 0 (block 0) and page 16 (block 1).
        unsafe {
            ((own + 16) as *mut u32).write_volatile(1);
            ((own + BLOCK + 16) as *mut u32).write_volatile(10);
        }
        let injected = AtomicUsize::new(0);
        // SAFETY: single thread; simulates a late write completing after `GetWriteWatch(RESET)` and after `own` was read.
        unsafe {
            c.written_back_lasting_watch_with(own, LEN, |off, n| {
                let snapshot = std::slice::from_raw_parts((own + off) as *const u8, n).to_vec();
                let step = injected.fetch_add(1, Relaxed);
                if off == 0 && step == 0 {
                    // Unannounced write for the next frame, after reset and after reading old bytes.
                    ((own + 16) as *mut u32).write_volatile(2);
                } else if off == BLOCK && step == 1 {
                    // Concurrent `written_back` in block 1 while block 1 is mid-copy: must force a retry immediately.
                    ((own + BLOCK + 16) as *mut u32).write_volatile(20);
                    c.written_back(own + BLOCK + 16, 4);
                }
                std::ptr::copy_nonoverlapping(snapshot.as_ptr(), (card + off) as *mut u8, n);
            });
        }
        // Block 1 had a concurrent `written_back` and was retried immediately, so card already holds 20.
        assert_eq!(unsafe { ((card + BLOCK + 16) as *const u32).read_volatile() }, 20);
        assert!(c.again.load(Relaxed) >= 1, "expected block 1 retry after concurrent written_back");
        // Block 0's unannounced mid-copy write re-marked page 0 dirty, so the next pass must pick up 2.
        assert_eq!(unsafe { ((card + 16) as *const u32).read_volatile() }, 1);
        unsafe { c.written_back_lasting_watch(own, LEN) };
        assert_eq!(unsafe { ((card + 16) as *const u32).read_volatile() }, 2);
        unsafe { free_write_watch(own) };
    }

    #[test]
    fn what_threads_are_done_with_while_unchanged_pages_are_left_out_is_there_in_the_end() {
        const LEN: usize = 2 * BLOCK;
        const THREADS: usize = 4;
        let own = alloc_write_watch(LEN);
        let card_buf = vec![0u64; LEN / 8 + 8];
        let card = (card_buf.as_ptr() as usize).next_multiple_of(LINE);
        // SAFETY: `own` is `MEM_WRITE_WATCH`, `card` is aligned and outlives `c`.
        let c = unsafe { Cached::new_with_watch(own, card, LEN, true) };
        for round in 0..40u32 {
            let working = AtomicUsize::new(THREADS);
            std::thread::scope(|s| {
                for thread in 0..THREADS {
                    let (c, working) = (&c, &working);
                    s.spawn(move || {
                        for n in 0..3000u32 {
                            let word = (n.wrapping_mul(2654435761) >> 8) as usize % (LEN / 4 / THREADS) * THREADS + thread;
                            // SAFETY: disjoint words per thread inside `[own, own + LEN)`.
                            unsafe {
                                ((own + 4 * word) as *mut u32).write_volatile((n + round) % 3);
                                c.written_back(own + 4 * word, 4);
                            }
                        }
                        working.fetch_sub(1, SeqCst);
                    });
                }
                while working.load(SeqCst) != 0 {
                    // SAFETY: as above.
                    unsafe { c.written_back_lasting_watch(own, LEN) };
                }
            });
            // SAFETY: nobody writes any more; every write above was announced with `written_back`.
            let [a, b] = [own, card].map(|at| unsafe { std::slice::from_raw_parts(at as *const u8, LEN) });
            assert!(a == b, "round {round}: old bytes over new ones");
        }
        unsafe { free_write_watch(own) };
    }

    struct SlotsGuard(Option<bool>);

    impl SlotsGuard {
        fn set(on: bool) -> Self {
            Self(crate::engine::parts::TEST_CACHED_SLOTS.replace(Some(on)))
        }
    }

    impl Drop for SlotsGuard {
        fn drop(&mut self) {
            crate::engine::parts::TEST_CACHED_SLOTS.set(self.0);
        }
    }

    #[test]
    fn slot_overlap_check_distinguishes_blocks_and_versions() {
        let pack = |ver: u64, active: bool, tag: u64| {
            ((ver & SLOT_VER_MASK) << SLOT_VER_SHIFT) | if active { SLOT_ACTIVE } else { 0 } | (tag & SLOT_TAG_MASK)
        };
        // Idle and unchanged: clean even if the previous tag matched block `b` or `ALL_BLOCKS`.
        assert!(!slot_may_overlap_block(pack(5, false, 3), pack(5, false, 3), 3));
        assert!(!slot_may_overlap_block(pack(5, false, SLOT_ALL_BLOCKS), pack(5, false, SLOT_ALL_BLOCKS), 3));
        // Active at `before` with `dv == 0`: overlaps iff its tag hits `b`.
        assert!(slot_may_overlap_block(pack(5, true, 3), pack(5, true, 3), 3));
        assert!(slot_may_overlap_block(pack(5, true, 3), pack(5, false, 3), 3));
        assert!(slot_may_overlap_block(pack(5, true, SLOT_ALL_BLOCKS), pack(5, false, SLOT_ALL_BLOCKS), 3));
        assert!(!slot_may_overlap_block(pack(5, true, 4), pack(5, true, 4), 3));
        assert!(!slot_may_overlap_block(pack(5, true, 4), pack(5, false, 4), 3));
        // `dv == 1` starting from idle: overlaps iff the new call's tag hits `b`.
        assert!(slot_may_overlap_block(pack(5, false, 4), pack(6, false, 3), 3));
        assert!(slot_may_overlap_block(pack(5, false, 4), pack(6, true, SLOT_ALL_BLOCKS), 3));
        assert!(!slot_may_overlap_block(pack(5, false, 3), pack(6, false, 4), 3));
        // `dv == 1` starting from active: overlaps if either the finishing or the new call hits `b`.
        assert!(slot_may_overlap_block(pack(5, true, 3), pack(6, false, 4), 3));
        assert!(slot_may_overlap_block(pack(5, true, 4), pack(6, true, 3), 3));
        assert!(!slot_may_overlap_block(pack(5, true, 4), pack(6, false, 5), 3));
        // `dv >= 2`: intermediate call tag was overwritten -> conservative retry.
        assert!(slot_may_overlap_block(pack(5, false, 4), pack(7, false, 4), 3));
        // 47-bit version wraparound (`SLOT_VER_MASK -> 0` is `dv == 1`).
        assert!(!slot_may_overlap_block(pack(SLOT_VER_MASK, false, 3), pack(0, false, 4), 3));
        assert!(slot_may_overlap_block(pack(SLOT_VER_MASK, false, 4), pack(0, false, 3), 3));
    }

    #[test]
    fn send_wc_slot_nofence_matches_send_wc_for_small_and_unaligned_slices() {
        let mut src = Box::new(Memory([0; 1 << 14]));
        let mut dst = Box::new(Memory([0xaa; 1 << 14]));
        for (i, b) in src.0.iter_mut().enumerate() {
            *b = (i.wrapping_mul(53) ^ (i >> 2)) as u8;
        }
        // Every destination alignment mod 64 for 92-byte draw records (covers both `lines == 0` and `lines == 64`).
        for doff in 0..LINE {
            dst.0.fill(0xaa);
            // SAFETY: disjoint heap buffers within `1 << 14`.
            unsafe {
                send_wc_slot_nofence(src.0.as_ptr().add(3), dst.0.as_mut_ptr().add(doff), 92);
                wc_fence();
            }
            assert!(dst.0[..doff].iter().all(|&b| b == 0xaa), "clobbered before doff={doff}");
            assert_eq!(&dst.0[doff..doff + 92], &src.0[3..95], "mismatch doff={doff}");
            assert!(dst.0[doff + 92..].iter().all(|&b| b == 0xaa), "clobbered after doff={doff}");
        }
        for &(so, doff, len) in &[(0, 0, 0), (1, 13, 17), (5, 32, 64), (7, 1, 255), (3, 17, 1024)] {
            dst.0.fill(0xaa);
            // SAFETY: disjoint heap buffers within `1 << 14`.
            unsafe {
                send_wc_slot_nofence(src.0.as_ptr().add(so), dst.0.as_mut_ptr().add(doff), len);
                wc_fence();
            }
            assert!(dst.0[..doff].iter().all(|&b| b == 0xaa), "clobbered before ({so},{doff},{len})");
            assert_eq!(&dst.0[doff..doff + len], &src.0[so..so + len], "mismatch ({so},{doff},{len})");
            assert!(dst.0[doff + len..].iter().all(|&b| b == 0xaa), "clobbered after ({so},{doff},{len})");
        }
    }

    #[test]
    fn isolated_slots_keep_newest_bytes_under_concurrent_whole_and_watch() {
        let _guard = SlotsGuard::set(true);
        // Part A: deterministic re-entrant block-tag retry check.
        const LEN_A: usize = 3 * BLOCK + 4096;
        let room = |len: usize| vec![0u64; len / 8 + 8];
        let (own_a, card_a) = (room(LEN_A), room(LEN_A));
        let line_of = |v: &[u64]| (v.as_ptr() as usize).next_multiple_of(LINE);
        let (from_a, to_a) = (line_of(&own_a), line_of(&card_a));
        // SAFETY: aligned disjoint test buffers.
        let c_a = unsafe { Cached::new(from_a, to_a, LEN_A) };
        let word = |at: usize, off: usize, value: u32| unsafe { ((at + off) as *mut u32).write_volatile(value) };
        let words = |at: usize, len: usize| (0..len / 4).map(move |i| unsafe { ((at + 4 * i) as *const u32).read_volatile() });
        let blocks = Mutex::new(Vec::new());
        c_a.whole(from_a, LEN_A, |off, n| unsafe {
            let read = std::slice::from_raw_parts((from_a + off) as *const u8, n).to_vec();
            let mut blocks = blocks.lock().unwrap();
            blocks.push(off / BLOCK);
            match blocks[..] {
                [0] | [0, 0] => (word(from_a, 8, 5 + blocks.len() as u32), c_a.written_back(from_a + 8, 4)),
                [0, 0, 0] => (word(from_a, BLOCK + 8, 8), c_a.written_back(from_a + BLOCK + 8, 4)),
                [0, 0, 0, 1] => (word(from_a, 12, 9), c_a.written_back(from_a + 12, 4)),
                _ => ((), true),
            };
            std::ptr::copy_nonoverlapping(read.as_ptr(), (to_a + off) as *mut u8, n);
        });
        assert_eq!(*blocks.lock().unwrap(), [0, 0, 0, 1, 2, 3]);
        assert!(words(from_a, LEN_A).eq(words(to_a, LEN_A)), "old bytes over new ones");
        let line_a = c_a.line();
        assert!(
            line_a.starts_with("5 stretches")
                && line_a.contains(", 2 blocks of them again")
                && line_a.contains("; 4 via isolated slots (XIAOHU_NATIVE_PC_CACHED_SLOTS=1)"),
            "{line_a}"
        );
        let line_a2 = c_a.line();
        assert!(line_a2.starts_with("0 stretches") && !line_a2.contains("isolated slots"), "{line_a2}");

        // Part B: 4-thread stress racing `written_back_whole` and `written_back_lasting_watch`
        // (12 rounds = 48 threads within `WRITER_SLOTS`, then 5 rounds crossing the 64-slot fallback boundary).
        const LEN_B: usize = 2 * BLOCK;
        const THREADS: usize = 4;
        let own_b = alloc_write_watch(LEN_B);
        let card_b_buf = room(LEN_B);
        let card_b = line_of(&card_b_buf);
        // SAFETY: `own_b` is `MEM_WRITE_WATCH`, `card_b` is aligned and outlives `c_b`.
        let c_b = unsafe { Cached::new_with_watch(own_b, card_b, LEN_B, true) };
        let run_rounds = |rounds: std::ops::Range<u32>| {
            for round in rounds {
                let working = AtomicUsize::new(THREADS);
                std::thread::scope(|s| {
                    for thread in 0..THREADS {
                        let (c, working) = (&c_b, &working);
                        s.spawn(move || {
                            let _g = SlotsGuard::set(true);
                            for n in 0..2000u32 {
                                let w = (n.wrapping_mul(2654435761) >> 8) as usize % (LEN_B / 4 / THREADS) * THREADS + thread;
                                // SAFETY: disjoint words per thread inside `[own_b, own_b + LEN_B)`.
                                unsafe {
                                    ((own_b + 4 * w) as *mut u32).write_volatile((n + round) % 3);
                                    c.written_back(own_b + 4 * w, 4);
                                }
                            }
                            working.fetch_sub(1, SeqCst);
                        });
                    }
                    while working.load(SeqCst) != 0 {
                        // SAFETY: as above.
                        unsafe {
                            if round % 2 == 0 {
                                c_b.written_back_whole(own_b, LEN_B);
                            } else {
                                c_b.written_back_lasting_watch(own_b, LEN_B);
                            }
                        }
                    }
                });
                // SAFETY: nobody writes any more; every write above was announced with `written_back`.
                let [a, b] = [own_b, card_b].map(|at| unsafe { std::slice::from_raw_parts(at as *const u8, LEN_B) });
                assert!(a == b, "round {round}: old bytes over new ones");
            }
        };
        run_rounds(0..12);
        assert_eq!(c_b.writer_count.load(Acquire), 12 * THREADS);
        let line_b = c_b.line();
        assert!(line_b.contains("; 96000 via isolated slots (XIAOHU_NATIVE_PC_CACHED_SLOTS=1)"), "{line_b}");
        run_rounds(12..17);
        assert!(c_b.writer_count.load(Acquire) >= WRITER_SLOTS);
        unsafe { free_write_watch(own_b) };
    }

    #[test]
    fn isolated_slots_fall_back_cleanly_past_capacity_and_on_toggle() {
        let (own, mut card) = (Box::new(Memory([0x5a; 1 << 14])), Box::new(Memory([0; 1 << 14])));
        let from = own.0.as_ptr() as usize;
        // SAFETY: aligned disjoint test buffers.
        let c_full = unsafe { Cached::new(from, card.0.as_mut_ptr() as usize, 1 << 14) };
        c_full.writer_count.store(WRITER_SLOTS, SeqCst);
        {
            let _g = SlotsGuard::set(true);
            // SAFETY: inside `own`.
            assert!(unsafe { c_full.written_back(from + 64, 92) });
        }
        assert_eq!(&card.0[64..156], &own.0[64..156]);
        assert_ne!(c_full.pieces[0].0.load(Relaxed), 0, "overflow must fall back to pieces[b]");
        let line_full = c_full.line();
        assert!(line_full.starts_with("1 stretches ") && !line_full.contains("isolated slots"), "{line_full}");

        // Live toggle ON -> OFF counts both stretches without losing bytes.
        card.0.fill(0);
        // SAFETY: aligned disjoint test buffers.
        let c_tog = unsafe { Cached::new(from, card.0.as_mut_ptr() as usize, 1 << 14) };
        {
            let _g = SlotsGuard::set(true);
            assert!(unsafe { c_tog.written_back(from + 64, 92) });
        }
        {
            let _g = SlotsGuard::set(false);
            assert!(unsafe { c_tog.written_back(from + 256, 92) });
        }
        assert_eq!(&card.0[64..156], &own.0[64..156]);
        assert_eq!(&card.0[256..348], &own.0[256..348]);
        let line_tog = c_tog.line();
        assert!(
            line_tog.starts_with("2 stretches ") && line_tog.contains("; 1 via isolated slots (XIAOHU_NATIVE_PC_CACHED_SLOTS=1)"),
            "{line_tog}"
        );
    }
}
