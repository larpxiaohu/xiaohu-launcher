//! Host views made once per record, for the lists of view slots a draw's
//! tables are read through (`crate::draw`, `table_lists`).
//!
//! The title makes a view once, when it makes the resource, and a draw
//! copies its 32-byte record into the draw's table. None of the making of
//! the record's host view depends on the draw: here a record's host view is
//! made once, in a slot of the staged region of the shader-visible view
//! heap made first ([`use_region`]), and a list names that slot itself.
//! The staged slot holds its host resource. A list takes no hold of the
//! staged views it names: a view that ends waits, its slot and its host
//! resource kept, until every list that could have named it has ended (the
//! order of lists, below).
//!
//! A staged view is the view [`super::host::make`] makes for its record
//! until one of these, which are all there is:
//! - the title releases the resource a table entry's view names
//!   ([`forgot`]): the entry's generation moves;
//! - the host copy a buffer view found by address stops being the answer
//!   for that address ([`changed`]: a title buffer registered or
//!   unregistered there, a taken copy let go, a window made).
//!   A window of memory outside buffers and a texture's host copy are let
//!   go only when nothing holds their host resource, and a staged view
//!   holds it: they do not change under one;
//! - with `crate::texevents` or `crate::formatviews` on, the texture a
//!   placed texture's view shows changes: its entry is made, replaced or
//!   removed at the title's events, or a texture object comes to lie or
//!   lies no more at its address ([`changed`] of the address, by
//!   `crate::texevents` and `crate::resource`).
//!
//! Each is told at its event, and the views it meets answer no more from
//! then on: a bind finds none and makes the view again, in another slot
//! (the old one ends, below, when it is let go). Nothing is checked at a
//! use.
//!
//! **The order of lists.** A draw state that names staged slots is *live*
//! ([`Live`]) from its first bind of tables through lists, with a serial of
//! a count that only grows, until its submission has run or it is reset or
//! dropped (`crate::draw`'s `State`: the title's list, with every host list
//! it was cut into). A staged view ends in one of these ways, which are all
//! there are: a kept view of a table's entry let go or replaced in its
//! entry ([`sweep`], a making); a view kept by address taken out of its map
//! (a change met it, [`sweep`]); a view made at a bind that a change met
//! while it was made (it was never put where another finds it); a set of
//! views of per-frame memory let go by its thread ([`FrameSet`]). Each first
//! makes the view answer no more (the entry's word cleared or replaced and
//! its place in the entry with it, the map's entry removed, the set's slots'
//! owners cleared), and only then reads the count as its stamp and waits
//! ([`retire`]); its slots go back and its host resources are let go when no
//! live list has a serial at or below the stamp. The serial is given and the
//! stamp read under one lock ([`ORDER`]): a list made live after the stamp
//! sees the view answer no more at its first look, and every list that may
//! have looked before is live with a serial at or below the stamp. So what a
//! live list found stands until it ends: a slot it named shows the same
//! view, and the view (its record, its resolved copy or texture) is read
//! through a plain reference, with no lock and no reference count taken for
//! the list ([`take`], [`find`]). A list that stays live holds back every view that
//! ends after it was made live (the report gives the age of the oldest).
//!
//! A view the title made of no resource (its own null views, shown where a
//! pass binds nothing) is staged as the host's null view of its kind.
//!
//! Views not staged, made at a single slot of the list's own: views whose
//! making is refused (they may be made later), and views when no staging
//! slot is free.
//!
//! **Views of resources** (records of a table entry, `super::Views`) are
//! kept in a table by the entry's index: one word answers the generation
//! it was made for and its slot ([`quick`]). A record's entry is locked
//! while its view is made, so it is made once.
//!
//! **Views of placed memory whose end the layer is told** are kept the
//! same way, in a table of their own ([`PLACED_TABLE`]): shader views of
//! placed textures and of mip handles, and views of the buffers of
//! streamed memory (`crate::pieces`: a view the title makes of a buffer
//! object placed in a streamed resource names the object's piece). Their
//! records name the view whole and have no index of `super::Views`; the
//! entry is given at the title's write of the view ([`carry`], [`named`])
//! and its number and generation ride in the record's carried words, which
//! the title's fills and copies take along. A record is not written again
//! when its view's slot changes (a change of what lies at the address, the
//! view let go as idle), so it cannot carry the slot: it carries the entry,
//! whose word gives the slot of the moment. An entry ends when what lies at
//! its address leaves ([`left`]: the registry's entry removed, a mip handle
//! released, `crate::texevents`; a piece released, `crate::pieces`), which
//! is what bounds the table: a title writes views of placed memory without
//! end, and nothing else says when the last record naming one is gone. A
//! view placed at the memory of a texture object ends so only where that
//! memory is released; elsewhere its entry stays, as its texture does
//! (`crate::resource` `PLACED_TEXTURES`). A record whose entry ended names
//! its view by the path below.
//!
//! Other views of placed memory that outlive a frame (placed buffers
//! outside the graphics heap and the pieces' range, whose end nothing
//! tells; a record that carries no entry, or one that ended) are kept in
//! maps by the record's words ([`SHARED`]), and a change finds those it
//! meets by their range ([`RANGED_PLACED`]) and says so on the view. All
//! let a view go that no list used for [`IDLE_FRAMES`] frames ([`sweep`]).
//!
//! **Views of per-frame memory** are not kept so. A placed buffer view
//! whose memory lies in the title's graphics heap (the transient pool and
//! the frame heaps: memory the title hands out anew every frame, with a
//! view made over it by a device call at each use) is made when the title makes it ([`carry`]), by the
//! calling thread, in a staging slot of that thread's set for the frame
//! ([`FrameSet`]); the record carries the slot, the set and the view's
//! place in it, and a bind takes the slot, and the view there
//! ([`Heap::framed`]), while the set has it ([`Heap::owner`]). A record
//! without one (made before the staging region was, or met by a change
//! since) is made by the thread that binds it, in its set, and found again
//! by that thread in that frame only. A set ends when its thread has begun
//! another frame, and its slots wait together as a staged view's does.
//!
//! **Views of bytes of the fed heap** are not made at all: a placed shader
//! view the title describes as raw or structured, whose buffer and bytes
//! lie in the graphics heap fed in the card's memory (`crate::heapfeed`),
//! reads the fed heap's one copy at a place that stands for the run,
//! whatever the title registers or releases (`super::host::fed_bytes` says
//! why). Its record carries the bytes' address and length
//! ([`carried_bytes`]), and a table's list names them by their place in the
//! heap view (`crate::draw`'s `bytes_word`): no slot, no view, nothing to
//! end. Typed and unordered views, views outside the fed heap, and all of
//! them before the fed heap's card buffer is made keep the path above (counted by why,
//! [`ways`]); so does one whose bytes a list cannot name so, and one read
//! by a stage whose program takes its entry as a slot alone, made at a bind.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering::AcqRel, Ordering::Acquire, Ordering::Relaxed};
use std::sync::atomic::{Ordering::Release, Ordering::SeqCst};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use windows::Win32::Graphics::Direct3D12::*;

use super::{KIND_SHIFT, MIP, PLACED, Record, View, view_at};
use crate::object::This;

/// Slots a thread takes from the region at a time.
const BLOCK: u32 = 256;
/// Frames after its last use at which a kept view is let go, and how often
/// the submitting thread looks.
const IDLE_FRAMES: u64 = 4;
const SWEEP_FRAMES: u64 = 4;
/// The views of per-frame memory a thread has in one set at most: past it
/// the thread begins another set within the frame (a title that presents
/// nothing for a long time has no frames to end one).
const FRAMED_MOST: usize = 1 << 15;
/// Runs of host copy changes kept for those that ask what was told since a
/// count ([`changes_in`]). A run groups consecutive changes with identical
/// `(range, taken)`. Keeping `1 << 18` runs avoids full-heap scans even when
/// world streaming bursts exceed the old 4,096-entry log.
const LOG: usize = 1 << 18;
/// How far back [`met_since`] looks, newest first: the old size of the log.
/// It walks the entries one by one for every view it is asked about, so it
/// keeps its old bound (and its old answer past it: "may have met").
const MET_SCAN: usize = 4096;
const BUFFER: u32 = 1;

/// On lines of memory of its own (64 bytes each): what recording threads
/// write, kept off the lines of what every one of them reads at each view
/// it names (a write to a line sends it from the other processors' caches).
#[repr(align(64))]
struct Apart<T>(T);

impl<T> std::ops::Deref for Apart<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

struct Heap {
    /// Held for its slots.
    _heap: ID3D12DescriptorHeap,
    cpu: usize,
    step: usize,
    /// The heap's slot of staging slot 0 (the region's first slot in the
    /// shader-visible view heap), and how many staging slots there are.
    base: u32,
    slots: u32,
    /// Slots never handed out start here.
    next: Apart<AtomicU32>,
    /// The heap's table of raw view shifts (`super::host::write_shift`).
    shifts: Option<Arc<super::host::Shifts>>,
    /// The heap's table of element strides and typed integer flags (`super::host::write_stride`).
    strides: Option<Arc<super::host::Strides>>,
    /// Slots given back.
    free: Apart<Mutex<Vec<u32>>>,
    /// Of each staging slot, the serial of the set of views of per-frame
    /// memory ([`FrameSet`]) that has it while the view there stands; 0:
    /// none (a slot of a kept view, a free one, or a view a change met).
    owner: Box<[AtomicU64]>,
    /// Of each staging slot, the view of per-frame memory a set made there
    /// ([`FrameSet::add`], stored before the owner): what a record that
    /// carries the slot is found by while its owner is the record's set.
    /// Null once the slot went back.
    framed: Box<[AtomicPtr<Framed>]>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Heap {}
// SAFETY: as above.
unsafe impl Sync for Heap {}

/// The region of the shader-visible view heap made first
/// (`super::host::HostHeap::new`).
static REGION: Apart<OnceLock<Heap>> = Apart(OnceLock::new());

/// Staging slots `base..base + slots` of the
/// shader-visible view heap `heap` (its slot 0 at `cpu`, `step` bytes
/// apart) hold the staged views; its table of raw view shifts is
/// `shifts`. The first view heap made gives them; a later one is told
/// nothing.
pub(crate) fn use_region(
    heap: &ID3D12DescriptorHeap,
    cpu: usize,
    step: u32,
    base: u32,
    slots: u32,
    shifts: Option<Arc<super::host::Shifts>>,
    strides: Option<Arc<super::host::Strides>>,
) {
    let made = REGION.set(Heap {
        _heap: heap.clone(),
        cpu: cpu + base as usize * step as usize,
        step: step as usize,
        next: Apart(AtomicU32::new(0)),
        shifts,
        strides,
        free: Apart(Mutex::new(Vec::new())),
        base,
        slots,
        owner: (0..slots).map(|_| AtomicU64::new(0)).collect(),
        framed: (0..slots).map(|_| AtomicPtr::new(std::ptr::null_mut())).collect(),
    });
    if made.is_ok() {
        STAGE_BASE.store(base, Relaxed);
        STAGE_SLOTS.store(slots, Release);
    } else {
        tracing::warn!("staged views: a second shader-visible view heap, the lists of its tables name single slots, not staged views");
    }
}

/// Lock-free mirror of `(REGION.base, REGION.slots)` for `numbered`
/// (`XIAOHU_BIND_TLS_HOIST`), eliminating `OnceLock::get` + `Heap` deref.
static STAGE_BASE: AtomicU32 = AtomicU32::new(0);
static STAGE_SLOTS: AtomicU32 = AtomicU32::new(0);

/// Whether `heap` is the view heap that holds the staged views.
pub(crate) fn region_in(heap: &ID3D12DescriptorHeap) -> bool {
    REGION.get().is_some_and(|r| windows::core::Interface::as_raw(&r._heap) == windows::core::Interface::as_raw(heap))
}

fn heap() -> Option<&'static Heap> {
    REGION.get()
}

/// The staging slot heap slot `index` is, numbered from 0 (`crate::draw`'s
/// bits per slot); none outside the region.
#[inline]
pub(crate) fn numbered(index: u32) -> Option<usize> {
    if crate::perf_flags::bind_tls_hoist() {
        let slots = STAGE_SLOTS.load(Acquire);
        if slots == 0 {
            return None;
        }
        let base = STAGE_BASE.load(Relaxed);
        let n = index.wrapping_sub(base);
        return (n < slots).then_some(n as usize);
    }
    let heap = heap()?;
    index.checked_sub(heap.base).filter(|&n| n < heap.slots).map(|n| n as usize)
}

/// Where staging slot `slot` is.
fn cpu(heap: &Heap, slot: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
    D3D12_CPU_DESCRIPTOR_HANDLE { ptr: heap.cpu + slot as usize * heap.step }
}

/// A host view in a staging slot, with the host resource it shows. Its
/// slot is given back and its resource let go when its kept view is
/// dropped, which only the order of lists does ([`retire`]).
pub(crate) struct Staged {
    slot: u32,
    /// The slot's index in its heap.
    index: u32,
    resource: Option<ID3D12Resource>,
    /// Diagnostics: what its making noted (`crate::nullviews::last`), for
    /// the stages that read it.
    #[cfg(feature = "diagnostics")]
    why: u8,
}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Staged {}
// SAFETY: as above.
unsafe impl Sync for Staged {}

impl Drop for Staged {
    fn drop(&mut self) {
        if let Some(heap) = heap() {
            heap.free.lock().unwrap_or_else(|e| e.into_inner()).push(self.slot);
        }
        // A running submission may still read it.
        if let Some(resource) = self.resource.take() {
            crate::host::retire_com_one(resource);
        }
    }
}

/// The staging slots of the views one thread made of per-frame memory
/// while it had this set (one frame of its views, or [`FRAMED_MOST`]),
/// the views, and the host resources they show, each once. The thread
/// holds its current set (and a change looking through the sets, for the
/// while it looks): when it lets go, the set ends, its slots answering no
/// more, and its slots, views and resources wait together as a staged
/// view does ([`retire`]).
pub(crate) struct FrameSet {
    /// Its number, never 0 and never another set's: what a record that
    /// carries one of its slots names it by.
    serial: u64,
    inner: Mutex<SetInner>,
}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for FrameSet {}
// SAFETY: as above.
unsafe impl Sync for FrameSet {}

#[derive(Default)]
struct SetInner {
    slots: Vec<u32>,
    resources: Vec<ID3D12Resource>,
    /// Its views, by their place in the set (what a record carries).
    framed: Vec<Arc<Framed>>,
}

/// Sets not yet ended, now (the slots they hold are counted from
/// [`OPEN_SETS`] when asked, not at each view made); sets given back after
/// they ended and slots they held, since the start.
static SETS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static SERIALS: AtomicU64 = AtomicU64::new(1);
/// The sets not ended: what a change looks through ([`changed`]).
static OPEN_SETS: Mutex<Vec<Weak<FrameSet>>> = Mutex::new(Vec::new());
/// The memory every set's views lie in, since the start: from the lowest
/// start to the highest end. A change outside it looks through no set
/// ([`changed`]).
static FRAMED_FROM: AtomicU64 = AtomicU64::new(u64::MAX);
static FRAMED_TO: AtomicU64 = AtomicU64::new(0);

impl FrameSet {
    fn new() -> Arc<Self> {
        SETS[0].fetch_add(1, Relaxed);
        let set = Arc::new(FrameSet { serial: SERIALS.fetch_add(1, Relaxed), inner: Mutex::default() });
        let mut open = OPEN_SETS.lock().unwrap_or_else(|e| e.into_inner());
        open.retain(|s| s.strong_count() > 0);
        open.push(Arc::downgrade(&set));
        set
    }

    /// The set has `framed`, in its slot, showing `resource`: its place in
    /// the set. The slot is the set's from here on ([`Heap::owner`]), and
    /// the view is found there ([`Heap::framed`], stored first: a bind
    /// that finds the owner finds the view).
    fn add(&self, heap: &Heap, framed: Framed, resource: Option<ID3D12Resource>) -> (Arc<Framed>, u32) {
        use windows::core::Interface;
        let slot = framed.slot;
        // Before it is among the set's views: a change that does not find
        // it there, or that found its memory outside all the sets' views,
        // was told before the making's check ([`Mine::frame`]).
        // (Each only ever moves outward: one that holds the range already
        // is left unwritten, as nearly every view finds it.)
        if framed.range.0 < FRAMED_FROM.load(SeqCst) {
            FRAMED_FROM.fetch_min(framed.range.0, SeqCst);
        }
        if framed.range.1 > FRAMED_TO.load(SeqCst) {
            FRAMED_TO.fetch_max(framed.range.1, SeqCst);
        }
        let framed = Arc::new(framed);
        heap.framed[slot as usize].store(Arc::as_ptr(&framed).cast_mut(), Release);
        heap.owner[slot as usize].store(self.serial, Release);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if crate::perf_flags::desc_make_fast() && inner.slots.is_empty() {
            inner.slots.reserve(64);
            inner.framed.reserve(64);
        }
        inner.slots.push(slot);
        let mut drop_outside = None;
        if let Some(resource) = resource {
            if !inner.resources.iter().any(|r| r.as_raw() == resource.as_raw()) {
                inner.resources.push(resource);
            } else if crate::perf_flags::desc_make_fast() {
                drop_outside = Some(resource);
            }
        }
        inner.framed.push(framed.clone());
        let pos = inner.framed.len() as u32 - 1;
        drop(inner);
        drop(drop_outside);
        (framed, pos)
    }

    /// The slots it has.
    #[cfg(feature = "diagnostics")]
    fn len(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).slots.len()
    }
}

impl Drop for FrameSet {
    /// The set ends: its slots answer no more (their owners cleared), and
    /// only then do they wait, with its views and resources ([`retire`]).
    fn drop(&mut self) {
        let inner = std::mem::take(self.inner.get_mut().unwrap_or_else(|e| e.into_inner()));
        SETS[0].fetch_sub(1, Relaxed);
        if let Some(heap) = heap() {
            for &slot in &inner.slots {
                heap.owner[slot as usize].store(0, Release);
            }
        }
        retire(Ended::Set(inner));
    }
}

/// A view of per-frame memory in a slot of a set ([`FrameSet`]).
#[repr(C)]
pub(crate) struct Framed {
    /// Its staging slot, and the slot's index in its heap.
    slot: u32,
    index: u32,
    /// The host copy it reads, resolved at its making after `stamp` was
    /// taken (as [`Kept::resolved`]). Kept in cache line 0 ahead of `view`.
    resolved: Option<Resolved>,
    /// The view's memory: a change told that meets it makes the view again.
    range: (u64, u64),
    /// [`SEQ`] when its making began.
    stamp: u64,
    /// Whether this framed resolution already names a non-uploaded shadow copy.
    store_ready: bool,
    #[cfg(feature = "diagnostics")]
    why: u8,
    view: View,
}

/// The count of lists made live, the live lists, and what ended and waits
/// for them ([`Live`], [`retire`]; the module notes, "The order of lists").
/// The serial is given and the stamp read under this lock, which is what
/// orders a list made live against a view that ended: whichever took the
/// lock first, the other sees what it did. It is taken once per live list
/// at each end of its life, and once per staged view or set that ends;
/// what is given back is dropped after it is let go.
/// Sorted set of live command-list serials in [`Order`]: uses a monotonic
/// `VecDeque<u64>` under `XIAOHU_STAGE_LIVE_AND_SHARD_FAST` (O(1) `push_back`
/// on `begin` and O(1) `pop_front` on FIFO `end`, zero BTree node allocs) or
/// `BTreeSet<u64>` when disabled.
struct LiveSet {
    deque: VecDeque<u64>,
    btree: BTreeSet<u64>,
    /// The frame lists were made live in: the first serial of each run of
    /// lists made live in one frame, with that frame's [`now`]. Those before
    /// the run of the oldest live list go at the next note.
    began: VecDeque<(u64, u64)>,
}

impl LiveSet {
    const fn new() -> Self {
        Self {
            deque: VecDeque::new(),
            btree: BTreeSet::new(),
            began: VecDeque::new(),
        }
    }

    /// The list of `serial`, just inserted, was made live in frame `now`.
    fn note_began(&mut self, serial: u64, now: u64) {
        if self.began.back().is_some_and(|&(_, frame)| frame == now) {
            return;
        }
        let oldest = self.first().copied().unwrap_or(serial);
        while self.began.get(1).is_some_and(|&(first, _)| first <= oldest) {
            self.began.pop_front();
        }
        self.began.push_back((serial, now));
    }

    /// The least [`now`] a live list was made live in (`u64::MAX`: no list
    /// is live; 0: not known). A list notes the use of a view kept by address
    /// when it takes it, so a view whose last use is before this is named by
    /// no live list. (The least of them all: a thread that records for the
    /// next frame has its own count, so a later list can have an earlier one.)
    fn oldest_began(&self) -> u64 {
        let Some(&oldest) = self.first() else { return u64::MAX };
        let from = self.began.partition_point(|&(first, _)| first <= oldest).saturating_sub(1);
        self.began.iter().skip(from).map(|&(_, frame)| frame).min().unwrap_or(0)
    }

    #[inline]
    fn insert(&mut self, serial: u64) {
        if crate::perf_flags::stage_live_and_shard_fast() {
            if self.deque.back().is_none_or(|&last| serial > last) {
                self.deque.push_back(serial);
            } else if let Err(pos) = self.deque.binary_search(&serial) {
                self.deque.insert(pos, serial);
            }
        } else {
            self.btree.insert(serial);
        }
    }

    #[inline]
    fn remove(&mut self, serial: &u64) {
        if crate::perf_flags::stage_live_and_shard_fast() {
            if self.deque.front() == Some(serial) {
                self.deque.pop_front();
            } else if let Ok(pos) = self.deque.binary_search(serial) {
                self.deque.remove(pos);
            }
        } else {
            self.btree.remove(serial);
        }
    }

    #[inline]
    fn first(&self) -> Option<&u64> {
        if crate::perf_flags::stage_live_and_shard_fast() {
            self.deque.front()
        } else {
            self.btree.first()
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        if crate::perf_flags::stage_live_and_shard_fast() {
            self.deque.is_empty()
        } else {
            self.btree.is_empty()
        }
    }

    #[cfg(test)]
    fn clear(&mut self) {
        self.deque.clear();
        self.btree.clear();
        self.began.clear();
    }

    #[cfg(any(feature = "diagnostics", test))]
    #[inline]
    fn len(&self) -> usize {
        if crate::perf_flags::stage_live_and_shard_fast() {
            self.deque.len()
        } else {
            self.btree.len()
        }
    }
}

struct Order {
    /// The last serial given (0: none yet).
    serial: u64,
    /// The serials of the live lists.
    live: LiveSet,
    /// What ended, with its stamp (`serial` when it ended), in the order of
    /// the stamps.
    ended: VecDeque<(u64, Ended)>,
}

static ORDER: Mutex<Order> = Mutex::new(Order { serial: 0, live: LiveSet::new(), ended: VecDeque::new() });

impl Order {
    /// Stamps and records `ended` under `ORDER`, returning any entries whose
    /// stamp is already below every live list's serial.
    fn retire_batch(&mut self, ended: impl IntoIterator<Item = Ended>) -> Vec<Ended> {
        let stamp = self.serial;
        let ended = ended.into_iter().inspect(|ended| match ended {
            Ended::Kept(_) => count(N::EndedViews),
            Ended::Set(_) => count(N::EndedSets),
            Ended::Freed(_) => {}
        });
        // Nothing can hold this batch back or precede it. Collecting directly
        // also lets a sweep hand its Vec through without copying the views.
        if self.live.is_empty() && self.ended.is_empty() && stamp < u64::MAX {
            return ended.collect();
        }
        for ended in ended {
            self.ended.push_back((stamp, ended));
        }
        self.ready()
    }

    /// What may be given back now: what ended with a stamp below every
    /// live list's serial (no list that could have found it is live).
    fn ready(&mut self) -> Vec<Ended> {
        let oldest = self.live.first().copied().unwrap_or(u64::MAX);
        if self.ended.front().is_none_or(|(stamp, _)| *stamp >= oldest) {
            return Vec::new();
        }
        // Stamps are ordered. Drain an exact-sized prefix so even a whole
        // sweep needs only one allocation while ORDER is held.
        let n = if self.ended.back().is_some_and(|(stamp, _)| *stamp < oldest) {
            self.ended.len()
        } else if self.ended.get(1).is_some_and(|(stamp, _)| *stamp >= oldest) {
            1
        } else {
            self.ended.partition_point(|(stamp, _)| *stamp < oldest)
        };
        self.ended.drain(..n).map(|(_, ended)| ended).collect()
    }
    /// Keeps `then` until every list live now has ended, or gives it back
    /// where none is live. What else is ready is left to the next list that
    /// ends: the caller may hold locks its drop would take.
    fn after_live(&mut self, then: Box<dyn FnOnce() + Send>) -> Option<Box<dyn FnOnce() + Send>> {
        if self.live.is_empty() {
            return Some(then);
        }
        self.ended.push_back((self.serial, Ended::Freed(Freed(Some(then)))));
        None
    }
}

/// What to do once no list live when it was let go is live still. Done at
/// its drop, which [`Order`] makes at that time and nothing does earlier.
struct Freed(Option<Box<dyn FnOnce() + Send>>);

impl Drop for Freed {
    fn drop(&mut self) {
        if let Some(then) = self.0.take() {
            then();
        }
    }
}

/// Runs `then` once every list live now has ended (its submission has run,
/// or it was reset or dropped), here and now if none is live: for memory a
/// list recorded but not submitted yet may name, which the submissions
/// running do not tell of (`crate::host::retire_after_lists`).
pub(crate) fn after_live_lists(then: Box<dyn FnOnce() + Send>) {
    let now = crate::lockzone::lock_zone!(&ORDER, "wait: stage ORDER", "hold: stage ORDER").after_live(then);
    if let Some(then) = now {
        then();
    }
}

/// What ended and waits ([`retire`]): a kept view (its staged slot and host
/// resource go when it is dropped, [`Staged`]), or a set of views of
/// per-frame memory with its slots and resources. Dropped when the last
/// list that may name it has ended: the slots are given back and the
/// resources let go then.
enum Ended {
    Kept(#[allow(dead_code)] Arc<Kept>),
    Set(SetInner),
    /// What waits with them though it is no view ([`after_live_lists`]).
    Freed(#[allow(dead_code)] Freed),
}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Ended {}

impl Drop for Ended {
    fn drop(&mut self) {
        let Ended::Set(inner) = self else { return };
        let SetInner { slots, resources, framed } = std::mem::take(inner);
        SETS[2].fetch_add(1, Relaxed);
        SETS[3].fetch_add(slots.len() as u64, Relaxed);
        if let Some(heap) = heap()
            && !slots.is_empty()
        {
            for f in &framed {
                // Per-frame views describe placed memory inline. Their title object is never needed.
                super::host::null_for_retired(&f.view, cpu(heap, f.slot), None);
                super::host::write_shift(heap.shifts.as_deref(), f.index, 0);
                super::host::write_stride(heap.strides.as_deref(), f.index, 0);
                heap.framed[f.slot as usize].store(std::ptr::null_mut(), Relaxed);
            }
            heap.free.lock().unwrap_or_else(|e| e.into_inner()).extend(slots);
        }
        drop(framed);
        // A running submission may still read them.
        crate::host::retire_references(resources);
    }
}

/// `ended`, which answers no more to any look begun from now on (the
/// caller made it so before this call: the module notes, "The order of
/// lists"), waits from now on: stamped with the last serial given, it is
/// given back once no live list has a serial at or below the stamp (at
/// once if none has). An `Arc<Kept>` that leaves the last place a look
/// finds it is let go here and nowhere else.
fn retire(ended: Ended) {
    retire_all(std::iter::once(ended));
}

/// [`retire`] of each of `ended`, under one lock.
fn retire_all(ended: impl IntoIterator<Item = Ended>) {
    let ready = {
        let mut order = crate::lockzone::lock_zone!(&ORDER, "wait: stage ORDER", "hold: stage ORDER");
        let ready = order.retire_batch(ended);
        // (A list that stays live holds back everything that ends after
        // it: said once.)
        if order.ended.len() > WAITING_MOST {
            static ONCE: std::sync::Once = std::sync::Once::new();
            let age = order.serial - order.live.first().copied().unwrap_or(order.serial);
            ONCE.call_once(|| {
                tracing::warn!(
                    waiting = order.ended.len(),
                    lists = age,
                    "staged views: ended views and sets wait for a list made live that many lists ago, their slots \
                     are not given back while it is live"
                )
            });
        }
        ready
    };
    let_go(ready);
}

/// Effective drop work of `ready`: when `XIAOHU_STAGE_REAP_WEIGHTED` is on
/// (default ON), each `Ended::Set` counts `1 + inner.framed.len()` so a large
/// per-frame set (hundreds of `Arc<Framed>` drops and `null_for_retired` D3D12
/// writes) offloads to `xiaohu-drop` instead of stalling `xiaohu-land`.
#[inline]
fn let_go_weight(ready: &[Ended]) -> usize {
    if crate::perf_flags::stage_reap_weighted() {
        ready
            .iter()
            .map(|e| match e {
                Ended::Kept(_) | Ended::Freed(_) => 1,
                Ended::Set(inner) => 1 + inner.framed.len(),
            })
            .sum()
    } else {
        ready.len()
    }
}

/// Lets go the ended views and sets no live list can find any more: a
/// burst (a sweep's, #889: 65,537 waited at once) on the releasing thread,
/// not on the thread that records or submits.
fn let_go(ready: Vec<Ended>) {
    if ready.is_empty() {
        return;
    }
    let _z = xiaohu_tracy::zone!("stage: let_go");
    if let_go_weight(&ready) >= REAPED_FROM {
        crate::host::drop_later(ready);
    } else {
        drop(ready);
    }
}

/// How many ended views and sets wait, and how many lists ago the oldest
/// live list was made live: what holds them back (`crate::poolheap`).
pub(crate) fn waiting() -> (usize, u64) {
    let order = crate::lockzone::lock_zone!(&ORDER, "wait: stage ORDER", "hold: stage ORDER");
    (order.ended.len(), order.live.first().map_or(0, |&oldest| order.serial - oldest))
}

/// [`LiveSet::oldest_began`] of the live lists now. Read before a map of
/// [`SHARED`] is locked for its sweep: a list made live after the read notes
/// the views it takes as used now.
fn oldest_began() -> u64 {
    crate::lockzone::lock_zone!(&ORDER, "wait: stage ORDER", "hold: stage ORDER").live.oldest_began()
}

/// From this many at once the ended are released by the reaper ([`let_go`]).
const REAPED_FROM: usize = 32;

/// Ended views and sets waiting past which [`retire`] says so once.
const WAITING_MOST: usize = 1 << 16;

/// A draw state's place in the order of lists (the module notes, "The
/// order of lists"): its serial while it is live, 0 otherwise. Made live
/// at its first bind of tables through lists ([`Live::begin`], before any
/// look at a staged view), it ends when its submission has run or it is
/// reset or dropped ([`Live::end`]). While it is live, what [`take`] and
/// [`find`] gave it stands: the slots stay with their views, and the
/// views' records may be read.
#[derive(Default)]
pub(crate) struct Live(u64);

impl Live {
    /// Its serial, given now if it is not live: the next of the count, its
    /// place among the live lists taken under the same lock.
    #[inline]
    pub(crate) fn begin(&mut self) -> u64 {
        if crate::perf_flags::stage_live_and_shard_fast() {
            if self.0 != 0 {
                return self.0;
            }
            return self.begin_cold();
        }
        self.begin_legacy()
    }

    #[cold]
    #[inline(never)]
    fn begin_cold(&mut self) -> u64 {
        let mut order = crate::lockzone::lock_zone!(&ORDER, "wait: stage ORDER", "hold: stage ORDER");
        order.serial += 1;
        self.0 = order.serial;
        let serial = self.0;
        order.live.insert(serial);
        order.live.note_began(serial, now());
        serial
    }

    #[inline(never)]
    fn begin_legacy(&mut self) -> u64 {
        if self.0 == 0 {
            let mut order = crate::lockzone::lock_zone!(&ORDER, "wait: stage ORDER", "hold: stage ORDER");
            order.serial += 1;
            self.0 = order.serial;
            let serial = self.0;
            order.live.insert(serial);
            order.live.note_began(serial, now());
        }
        self.0
    }

    /// Its serial, 0 if it is not live.
    pub(crate) fn serial(&self) -> u64 {
        self.0
    }

    /// It is live no more: what ended and waited only for it is given back.
    pub(crate) fn end(&mut self) {
        if self.0 == 0 {
            return;
        }
        let ready = {
            let mut order = crate::lockzone::lock_zone!(&ORDER, "wait: stage ORDER", "hold: stage ORDER");
            order.live.remove(&self.0);
            order.ready()
        };
        self.0 = 0;
        let_go(ready);
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.end();
    }
}

/// Changes of the host copies buffer views find by address (and placed texture
/// registry / texture object address lookups): a count, and the last [`LOG`]
/// runs, including which changed the gaps between taken buffers.
static SEQ: AtomicU64 = AtomicU64::new(0);
static CHANGES: Mutex<VecDeque<Change>> = Mutex::new(VecDeque::new());

/// Cache-line-isolated buffer-only sequence counter (`XIAOHU_EPOCH_NARROW`):
/// incremented only when a host buffer copy mapping changes ([`changed`] or
/// [`taken_changed`]), never on texture streaming or texture-object events.
/// Separate 64-byte line prevents cross-core false sharing with [`SEQ`].
#[repr(align(64))]
struct AlignedAtomicU64(AtomicU64);

static BUFFER_SEQ: AlignedAtomicU64 = AlignedAtomicU64(AtomicU64::new(0));

/// Cold telemetry counters for `XIAOHU_EPOCH_NARROW` (updated only under
/// [`CHANGES`] when `epoch_narrow()` is enabled; zero traffic when off):
/// - `[0]`: buffer copy changes (`BUFFER_SEQ` bumped)
/// - `[1]`: texture-registry events skipped from `BUFFER_SEQ` (`texevents::told`)
/// - `[2]`: texture-object events skipped from `BUFFER_SEQ` (`resource::object_changed`)
static EPOCH_NARROW_COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChangeKind {
    Buffer,
    TextureRegistry,
    TextureObject,
}

struct Change {
    // Both ends are inclusive: a reader can sample either count mid-run.
    first: u64,
    last: u64,
    range: (u64, u64),
    taken: bool,
}

/// The heap pass watches exact ranges for every event. Only changes to taken
/// memory can also move an adjacent loose window.
#[derive(Default)]
pub(crate) struct Changes {
    pub(crate) ranges: Vec<(u64, u64)>,
    pub(crate) taken: Vec<(u64, u64)>,
}

/// The host copy that answers for addresses in `[start, end)` may be
/// another from now on (`crate::shadow`): the staged buffer views there
/// answer no more and are made again at their next use, and the answers
/// the draw states keep (`crate::draw`'s `Memo`) are dropped. Called with
/// the copies' table locked: it takes no lock a making holds while it
/// finds a copy.
pub(crate) fn changed(start: u64, end: u64) {
    record_change(start, end, false, ChangeKind::Buffer);
}

/// As [`changed`], when the write-combined heap took or released a buffer.
pub(crate) fn taken_changed(start: u64, end: u64) {
    record_change(start, end, true, ChangeKind::Buffer);
}

/// A texture registry entry at `address` changed (`crate::texevents::told`)
/// without altering any host buffer copy (`shadow::BUFFERS`, `pieces`, `bufobj`).
/// Advances [`seq`] and invalidates staged texture views covering `address`,
/// while leaving [`buffer_seq`] intact under `XIAOHU_EPOCH_NARROW=1`.
pub(crate) fn placed_texture_changed(address: u64) {
    record_change(address, address.saturating_add(1), false, ChangeKind::TextureRegistry);
}

/// A non-buffer texture object at `address` changed (`crate::resource::object_changed`)
/// without altering any host buffer copy. Advances [`seq`] and invalidates staged
/// texture views covering `address`, while leaving [`buffer_seq`] intact under
/// `XIAOHU_EPOCH_NARROW=1`.
pub(crate) fn object_texture_changed(address: u64) {
    record_change(address, address.saturating_add(1), false, ChangeKind::TextureObject);
}

fn record_change(start: u64, end: u64, taken: bool, kind: ChangeKind) {
    if end <= start {
        return;
    }
    {
        let mut log = CHANGES.lock().unwrap_or_else(|e| e.into_inner());
        if crate::perf_flags::epoch_narrow() {
            match kind {
                ChangeKind::Buffer => {
                    // Advance BUFFER_SEQ before SEQ (both SeqCst) so any reader
                    // that observes the new SEQ is guaranteed to observe the
                    // corresponding buffer invalidation when sampling buffer_seq().
                    BUFFER_SEQ.0.fetch_add(1, SeqCst);
                    EPOCH_NARROW_COUNTS[0].fetch_add(1, Relaxed);
                }
                ChangeKind::TextureRegistry => {
                    EPOCH_NARROW_COUNTS[1].fetch_add(1, Relaxed);
                }
                ChangeKind::TextureObject => {
                    EPOCH_NARROW_COUNTS[2].fetch_add(1, Relaxed);
                }
            }
        }
        // Under the lock: the log's counts are in order. (After the change
        // itself: a making that began after this count saw the change.)
        append_change(&mut log, &SEQ, (start, end), taken);
    }
    // The kept views whose range it meets: their entries answer no more.
    // (After the count: a making that does not find this here sees it in
    // the log, [`take_kept`].)
    if let Some(ranged) = RANGED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        let (looked, searched) = ranged.meeting(start, end, |i, &generation| {
            if let Some(e) = entry_made(i) {
                let key = e.key.load(Acquire);
                if answers(key, generation) && e.key.compare_exchange(key, 0, AcqRel, Relaxed).is_ok() {
                    moved_now();
                    count(N::Cleared);
                }
            }
        });
        count_n(N::Looked, looked);
        count_n(N::Searched, searched);
    }
    // The same for the entries of placed textures and mip handles.
    if let Some(ranged) = RANGED_ENTRIES.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        let (looked, searched) = ranged.meeting(start, end, |i, &generation| {
            if let Some(e) = PLACED_TABLE.made(i) {
                let key = e.key.load(Acquire);
                if answers(key, generation) && e.key.compare_exchange(key, 0, AcqRel, Relaxed).is_ok() {
                    moved_now();
                    count(N::Cleared);
                }
            }
        });
        count_n(N::LookedPlaced, looked);
        count_n(N::Searched, searched);
    }
    // The views kept by address whose range it meets: said on the view,
    // which answers no more ([`take_placed`] makes it again at its next
    // use), and counted after, as a cleared key is: a list whose word names
    // its slot is taken again at its next bind (`crate::draw`'s `Built`).
    // Once a view: one met already was counted by the change that met it.
    // (After the count, as above. Nothing is dropped here: the index lets
    // go of a view only where its map does.)
    if let Some(ranged) = RANGED_PLACED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        let (looked, searched) = ranged.meeting(start, end, |_, kept| {
            if !kept.met.swap(true, AcqRel) {
                moved_now();
                count(N::MetPlaced);
            }
        });
        count_n(N::LookedPlaced, looked);
        count_n(N::Searched, searched);
    }
    // The views of per-frame memory it meets: their slots are their sets'
    // no more. None lies outside the memory the sets' views have lain in.
    // (Read after the count: a view made there meanwhile sees the change
    // in the log, [`FrameSet::add`].)
    if FRAMED_FROM.load(SeqCst) >= end || FRAMED_TO.load(SeqCst) <= start {
        count(N::PastFrames);
        return;
    }
    let Some(heap) = heap() else { return };
    let sets: Vec<Arc<FrameSet>> =
        OPEN_SETS.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(Weak::upgrade).collect();
    for set in sets {
        let inner = set.inner.lock().unwrap_or_else(|e| e.into_inner());
        count_n(N::LookedFramed, inner.framed.len() as u64);
        for f in inner.framed.iter().filter(|f| f.range.0 < end && start < f.range.1) {
            if heap.owner[f.slot as usize].compare_exchange(set.serial, 0, AcqRel, Relaxed).is_ok() {
                moved_now();
                count(N::Cleared);
            }
        }
    }
}

/// How often a record's staged slot as [`quick`] gives it, or as [`take`]
/// finds it by the record's words ([`SHARED`]), may have stopped being that
/// slot: an entry's key cleared or replaced, a slot's set owner cleared, a
/// view kept by address met by a change ([`changed`]), a view met by a
/// change while it was made (its bind's word), each counted after the
/// store. While the count is the same, a slot `quick` gave for a record
/// is the one it gives, and a view kept by address `take` found answers
/// still (`crate::draw`'s `Built`: a table's list walked again when it
/// moved). A set that ends clears its slots' owners uncounted, and a view
/// kept by address let go as idle ([`sweep`]) ends uncounted: no live list
/// names it ([`LiveSet::oldest_began`]). (One that a live list names has to
/// stay in [`RANGED_PLACED`]: out of it, a later change would find nothing to
/// count, and the list's word and its kept handle would stand on.)
static MOVED: AtomicU64 = AtomicU64::new(0);

fn moved_now() {
    MOVED.fetch_add(1, Release);
}

/// [`MOVED`], read before the [`quick`] loads it is to stand for.
pub(crate) fn moved() -> u64 {
    MOVED.load(Acquire)
}

fn append_change(log: &mut VecDeque<Change>, count: &AtomicU64, range: (u64, u64), taken: bool) {
    // Even a repeat invalidates answers made since the previous event.
    let seq = count.fetch_add(1, SeqCst) + 1;
    if let Some(tail) = log.back_mut().filter(|c| c.range == range && c.taken == taken) {
        tail.last = seq;
        return;
    }
    if log.len() == LOG {
        log.pop_front();
    }
    log.push_back(Change { first: seq, last: seq, range, taken });
}

/// The count of changes told ([`changed`], [`placed_texture_changed`],
/// [`object_texture_changed`]): shared stamp for staged views and cursors into
/// [`changes_in`] / [`met_since`].
pub(crate) fn seq() -> u64 {
    SEQ.load(SeqCst)
}

/// Buffer-only sequence counter for caches of host buffer copies (`shadow::find`,
/// `shadow::find_span`, VB/IB `InputKey`, indirect range caches, promoted CBVs,
/// `CopyMemo`, fed-heap byte views). Cannot index [`changes_in`] or [`met_since`].
///
/// When `XIAOHU_EPOCH_NARROW` is off (default), returns [`seq()`] identically
/// to the legacy path.
#[inline]
pub(crate) fn buffer_seq() -> u64 {
    if crate::perf_flags::epoch_narrow() {
        BUFFER_SEQ.0.load(SeqCst)
    } else {
        SEQ.load(SeqCst)
    }
}

/// One range per run intersecting `(after, upto]` as (start, end); `None`
/// if the log no longer has them all. With `upto` a count read before a
/// copy was found ([`seq`]), the changes that copy does not show are those
/// of later counts.
pub(crate) fn changes_in(after: u64, upto: u64) -> Option<Changes> {
    if upto <= after {
        return Some(Changes::default());
    }
    let log = CHANGES.lock().unwrap_or_else(|e| e.into_inner());
    logged_changes(&log, after, upto)
}

fn logged_changes(log: &VecDeque<Change>, after: u64, upto: u64) -> Option<Changes> {
    if log.front().is_none_or(|c| c.first > after + 1) {
        return None;
    }
    let mut changes = Changes::default();
    for change in log.iter().rev().skip_while(|c| c.first > upto).take_while(|c| c.last > after) {
        changes.ranges.push(change.range);
        if change.taken {
            changes.taken.push(change.range);
        }
    }
    Some(changes)
}

/// A buffer view's host copy as `super::host::buffer_copy` resolved it: the
/// copy, and the title range (address, bytes) the view reads there.
pub(crate) type Resolved = (Arc<crate::shadow::Shadow>, u64, u64);

/// A staged view's resolved copy (as [`Resolved`]), with the [`SEQ`] of its
/// making and the range whose changes make it again: what `readable` uses
/// in place of resolving the view again (`crate::draw`). It stands while
/// the view answers: a change that meets the range is told at its event.
pub(crate) type Answer<'a> = ((&'a Arc<crate::shadow::Shadow>, u64, u64), u64, (u64, u64));

/// Whether a change told after `stamp` met `[start, end)`; true too if the
/// log no longer has them all.
pub(crate) fn met_since(stamp: u64, range: (u64, u64)) -> bool {
    let log = CHANGES.lock().unwrap_or_else(|e| e.into_inner());
    met_in(&log, stamp, range)
}

fn met_in(log: &VecDeque<Change>, stamp: u64, (start, end): (u64, u64)) -> bool {
    // The oldest entry this looks at: [`MET_SCAN`] runs back from the newest.
    let oldest = log.get(log.len().saturating_sub(MET_SCAN));
    oldest.is_some_and(|c| c.first > stamp + 1)
        || log.iter().rev().take(MET_SCAN).take_while(|c| c.last > stamp).any(|c| c.range.0 < end && start < c.range.1)
}

/// Hashes a record's two words; and the keys of the per-list maps
/// (`crate::host::FastMap`): pointers, addresses and small numbers, each
/// word mixed once (no SipHash).
#[derive(Default)]
pub(crate) struct KeyHasher(u64);

impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(u64::from(b));
        }
    }
    fn write_u64(&mut self, x: u64) {
        let h = (self.0 ^ x ^ (x >> 32)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.0 = h ^ (h >> 29);
    }
    fn write_usize(&mut self, x: usize) {
        self.write_u64(x as u64);
    }
    fn write_u32(&mut self, x: u32) {
        self.write_u64(u64::from(x));
    }
    fn write_u8(&mut self, x: u8) {
        self.write_u64(u64::from(x));
    }
}

/// A kept view: a record's staged view, the one all threads name.
/// Hot read-only fields (`key`, `staged`, `resolved`, `is_nothing`, `is_buffer_only`)
/// are packed into cache line 0 ahead of `view: View` (`XIAOHU_STAGE_KEPT_LAYOUT`).
#[repr(C)]
pub(crate) struct Kept {
    /// The record's words (generation above, `i` below).
    key: u64,
    staged: Staged,
    /// Of a buffer view: the host copy it reads, resolved at its making
    /// after `stamp` was taken. It stands while the view answers. It holds
    /// the copy no longer than `staged` holds the copy's buffer (a window
    /// outside buffers goes only when nothing holds either,
    /// `crate::shadow::let_go_idle`).
    resolved: Option<Resolved>,
    /// Precomputed `of_nothing(&view)` so `readable` skips touching cold `view`.
    is_nothing: bool,
    /// Precomputed flag: `view` is a resolved buffer-only view (not nothing,
    /// not a texture, `placed_texture` is `None`), allowing `readable` to stay
    /// in cache line 0 (`XIAOHU_STAGE_KEPT_LAYOUT`).
    is_buffer_only: bool,
    /// Precomputed `super::host::is_texture_view(&view)` in cache line 0 so
    /// `State::list_entry_decoded` avoids touching cold `view` (`XIAOHU_LIST_ENTRY_FAST`).
    is_texture: bool,
    /// Precomputed flag in cache line 0 (`XIAOHU_RECORDER_FAST`): a staged
    /// texture view with no host-tracked copy, alias, twin, or placed target,
    /// for which `draw::readable` performs zero host-side work, and which ends
    /// when it could get one ([`noop_texture`]).
    is_noop_texture: bool,
    /// A buffer UAV view is resolved for a store, or already names a host copy that is not uploaded.
    store_ready: bool,
    /// Of a texture view: what a use of it finds it to be
    /// (`super::host::TextureUse`), found at its making after `stamp` was
    /// taken and after its host view was made. It stands while the view
    /// answers: each event that makes it another (`TextureUse` names them)
    /// makes the view again. It holds the host
    /// copy whose texture `staged` holds already, and no more: a view whose
    /// host side has a twin (an unordered view of a depth texture, whose
    /// host view is of the twin) keeps none, and its uses find it again.
    texture: Option<super::host::TextureUse>,
    /// The addresses whose changes the view is made again for ([`range`]).
    range: Option<(u64, u64)>,
    /// [`SEQ`] when its making began: every change up to it was there for
    /// the making to see.
    stamp: u64,
    /// Kept by address ([`SHARED`]): a change told since its making met
    /// `range` ([`changed`], which finds the view in [`RANGED_PLACED`]). It
    /// answers no more.
    met: AtomicBool,
    /// Kept by address: the frame of its last use plus one.
    used: AtomicU64,
    view: View,
}

impl Drop for Kept {
    fn drop(&mut self) {
        if let Some(resource) = &self.staged.resource
            && let Some(heap) = heap()
        {
            // Staged::drop publishes the slot to other threads and retires the resource.
            // Replace the descriptor while we still own both.
            super::host::null_for_retired(&self.view, cpu(heap, self.staged.slot), Some(resource));
            super::host::write_shift(heap.shifts.as_deref(), self.staged.index, 0);
            super::host::write_stride(heap.strides.as_deref(), self.staged.index, 0);
        }
    }
}

/// The kept views of table entries, by the entry's index, in pages made at
/// their first use. Hot lock-free fields (`key`, `view`, `used`) sit contiguous
/// in the first 24 bytes ahead of the cold mutation mutex (`XIAOHU_STAGE_KEPT_LAYOUT`).
#[repr(C)]
#[derive(Default)]
struct Entry {
    /// The record words it answers and its slot: the generation (with
    /// [`TEXTURE`] for what it views) above, the heap slot below; 0 none.
    key: AtomicU64,
    /// Where `kept` is, for a bind to read with no lock ([`kept_answering`]):
    /// stored before the key that names its slot, and cleared or replaced
    /// before the view is let go ([`retire`]); null none.
    view: AtomicPtr<Kept>,
    /// The frame of its last use plus one (written at most once a frame,
    /// [`touch`]); 0: it holds no view.
    used: AtomicU64,
    /// Of an entry of [`PLACED_TABLE`]: the generation it is given out at
    /// (0: never given), moved when it ends ([`left`]).
    generation: AtomicU32,
    /// Its kept view, made and let go under this lock.
    kept: Mutex<Option<Arc<Kept>>>,
}
const PAGE: usize = 1 << 12;
const PAGES: usize = 1 << 10;

/// Entries by index, in pages made at their first use.
struct Table([OnceLock<Box<[Entry]>>; PAGES]);

impl Table {
    /// Entry `i`, its page made now if it is not yet; none past the table.
    fn entry(&self, i: u32) -> Option<&Entry> {
        let page = self.0.get(i as usize / PAGE)?.get_or_init(|| (0..PAGE).map(|_| Entry::default()).collect());
        page.get(i as usize % PAGE)
    }

    /// Entry `i`, if its page is made.
    fn made(&self, i: u32) -> Option<&Entry> {
        self.0.get(i as usize / PAGE)?.get()?.get(i as usize % PAGE)
    }
}

static TABLE: Table = Table([const { OnceLock::new() }; PAGES]);
/// The entries of the views of placed memory whose end is told (shader
/// views of placed textures and of mip handles, views of the pieces of
/// streamed buffers), by the number their records carry ([`named`]).
static PLACED_TABLE: Table = Table([const { OnceLock::new() }; PAGES]);
/// The flag of [`Entry::key`] in the generation's kind bits (0 for a
/// table entry): the view is of a texture.
const TEXTURE: u32 = 1 << 31;

/// The table's entry `i`, its page made now if it is not yet; none past the
/// table.
fn entry(i: u32) -> Option<&'static Entry> {
    TABLE.entry(i)
}

/// The table's entry `i`, if its page is made.
fn entry_made(i: u32) -> Option<&'static Entry> {
    TABLE.made(i)
}

/// Hints the CPU to load the indexed staging [`Entry`] (64 bytes) for `r`
/// into L1 cache without allocating any page or touching revocable view
/// pointers. Frame-set records carry no table entry and are skipped.
#[cfg(target_arch = "x86_64")]
#[inline]
pub(crate) fn prefetch_entry(r: &Record) -> bool {
    use core::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
    let entry = match r.generation >> KIND_SHIFT {
        0 => entry_made(r.i),
        PLACED | MIP => carried_entry(r).and_then(|(i, _)| PLACED_TABLE.made(i)),
        _ => None,
    };
    if let Some(entry) = entry {
        // SAFETY: `made()` bounds-checks the index and acquires an already
        // published, permanently owned page; `_mm_prefetch` is a pure cache
        // hint addressing the 64-byte `Entry`.
        unsafe { _mm_prefetch::<_MM_HINT_T0>(std::ptr::from_ref(entry).cast()) };
        return true;
    }
    false
}

/// Whether the entry key `key` answers for records of `generation`.
fn answers(key: u64, generation: u32) -> bool {
    key != 0 && (key >> 32) as u32 & !TEXTURE == generation
}

/// The ranges of the kept views that have one, for [`changed`]: by the
/// view's id (`K`, whose default is its least value) what is kept with it
/// and the range, indexed by size class and block so changes only touch
/// ranges that can reach them.
enum Ranged<K, T> {
    Legacy(RangedLegacy<K, T>),
    Fast(RangedFast<K, T>),
}

impl<K, T> Default for Ranged<K, T> {
    fn default() -> Self {
        if crate::perf_flags::stage_ranged_fast() {
            Self::Fast(RangedFast::default())
        } else {
            Self::Legacy(RangedLegacy::default())
        }
    }
}

impl<K: Copy + Ord + std::hash::Hash + Default, T> Ranged<K, T> {
    fn insert(&mut self, id: K, with: T, from: u64, to: u64) -> Option<T> {
        match self {
            Self::Legacy(r) => r.insert(id, with, from, to),
            Self::Fast(r) => r.insert(id, with, from, to),
        }
    }

    fn remove(&mut self, id: K) -> Option<T> {
        match self {
            Self::Legacy(r) => r.remove(id),
            Self::Fast(r) => r.remove(id),
        }
    }

    fn meeting(&mut self, start: u64, end: u64, f: impl FnMut(K, &T)) -> (u64, u64) {
        match self {
            Self::Legacy(r) => r.meeting(start, end, f),
            Self::Fast(r) => r.meeting(start, end, f),
        }
    }

    #[cfg(any(feature = "diagnostics", test))]
    fn len(&self) -> usize {
        match self {
            Self::Legacy(r) => r.len(),
            Self::Fast(r) => r.len(),
        }
    }

    #[cfg(test)]
    fn contains_key(&self, id: &K) -> bool {
        match self {
            Self::Legacy(r) => r.by_id.contains_key(id),
            Self::Fast(r) => r.by_id.contains_key(id),
        }
    }
}

struct RangedLegacy<K, T> {
    by_id: HashMap<K, (T, u64, u64), BuildHasherDefault<KeyHasher>>,
    by_start: Vec<BTreeSet<(u64, K)>>,
    /// Per class, the blocks of 2^class bytes a range of the class touches
    /// (two at most: it is shorter than a block), each with the number of
    /// ranges that touch it.
    near: HashMap<(usize, u64), u32, BuildHasherDefault<KeyHasher>>,
}

impl<K, T> Default for RangedLegacy<K, T> {
    fn default() -> Self {
        RangedLegacy { by_id: HashMap::default(), by_start: Vec::new(), near: HashMap::default() }
    }
}

impl<K: Copy + Ord + std::hash::Hash + Default, T> RangedLegacy<K, T> {
    /// A range of this class is shorter than 2^class bytes.
    #[inline]
    fn class(from: u64, to: u64) -> usize {
        (u64::BITS - to.saturating_sub(from).max(1).leading_zeros()) as usize
    }

    /// The first and the last of `class`'s blocks that `[from, to)` touches.
    #[inline]
    fn blocks(class: usize, from: u64, to: u64) -> (u64, u64) {
        let block = |at: u64| at.checked_shr(class as u32).unwrap_or(0);
        (block(from), block(to.saturating_sub(1).max(from)))
    }

    /// What was kept with `id` before, if it had a range.
    fn insert(&mut self, id: K, with: T, from: u64, to: u64) -> Option<T> {
        let was = self.remove(id);
        let class = Self::class(from, to);
        if self.by_start.len() <= class {
            self.by_start.resize_with(class + 1, BTreeSet::new);
        }
        self.by_start[class].insert((from, id));
        let (first, last) = Self::blocks(class, from, to);
        for block in first..=last {
            *self.near.entry((class, block)).or_default() += 1;
        }
        self.by_id.insert(id, (with, from, to));
        was
    }

    /// What was kept with `id`, if it had a range.
    fn remove(&mut self, id: K) -> Option<T> {
        let (with, from, to) = self.by_id.remove(&id)?;
        let class = Self::class(from, to);
        self.by_start[class].remove(&(from, id));
        let (first, last) = Self::blocks(class, from, to);
        for block in first..=last {
            if let Some(n) = self.near.get_mut(&(class, block)) {
                *n -= 1;
                if *n == 0 {
                    self.near.remove(&(class, block));
                }
            }
        }
        Some(with)
    }

    /// `f` for the ids whose range meets `[start, end)`, with what is kept
    /// with them; the number of ids looked at, and of classes searched.
    fn meeting(&self, start: u64, end: u64, mut f: impl FnMut(K, &T)) -> (u64, u64) {
        const FEW: u64 = 4;
        let (mut looked, mut searched) = (0, 0);
        for (class, starts) in self.by_start.iter().enumerate() {
            if starts.is_empty() {
                continue;
            }
            let (first, last) = Self::blocks(class, start, end);
            if last - first < FEW && (first..=last).all(|block| !self.near.contains_key(&(class, block))) {
                continue;
            }
            searched += 1;
            let reach = 1u64.checked_shl(class as u32).map_or(u64::MAX, |b| b - 1);
            for &(_, id) in starts.range((start.saturating_sub(reach), K::default())..(end, K::default())) {
                looked += 1;
                if let Some((with, _, to)) = self.by_id.get(&id)
                    && start < *to
                {
                    f(id, with);
                }
            }
        }
        (looked, searched)
    }

    #[cfg(any(feature = "diagnostics", test))]
    fn len(&self) -> usize {
        self.by_id.len()
    }
}

/// Inline single-ID bucket for `RangedFast::near_ids` (zero heap allocation
/// for blocks containing one range).
enum SmallIds<K> {
    One(K),
    Many(Vec<K>),
}

impl<K: Copy + Eq> SmallIds<K> {
    #[inline]
    fn push(&mut self, id: K) {
        match self {
            Self::One(first) => *self = Self::Many(vec![*first, id]),
            Self::Many(v) => v.push(id),
        }
    }

    #[inline]
    fn remove(&mut self, id: K) -> bool {
        match self {
            Self::One(first) => *first == id,
            Self::Many(v) => {
                if let Some(pos) = v.iter().position(|&x| x == id) {
                    v.swap_remove(pos);
                }
                v.is_empty()
            }
        }
    }
}

/// Block-bucketed `Ranged` index (`XIAOHU_STAGE_RANGED_FAST`): eliminates
/// `BTreeSet<(u64, K)>` node allocations and rebalancing on every `insert` and
/// `remove`, updates unchanged ranges in place in 1 hash lookup, skips empty
/// size classes via a `u128` bitmask, serves narrow `meeting` queries directly
/// from `near_ids` buckets, and orders a class by its ranges' starts only for
/// wide queries (`last - first >= FEW`): in a set kept in order from the first
/// one on ([`RangedFast::ordered`]), or in a `Vec` sorted again at the first
/// one after every change of the class.
struct RangedFast<K, T> {
    by_id: HashMap<K, (T, u64, u64), BuildHasherDefault<KeyHasher>>,
    near_ids: HashMap<(usize, u64), SmallIds<K>, BuildHasherDefault<KeyHasher>>,
    class_counts: [u32; 65],
    non_empty: u128,
    /// Whether the classes a wide query asked for stay in order
    /// (`XIAOHU_STAGE_RANGED_ORDERED`): a class is then sorted once a run,
    /// not under the copies' table lock at each change of a buffer that
    /// follows a change of the class.
    keep_order: bool,
    /// By class, its ids by their ranges' starts, from its first wide query
    /// on: what [`RangedLegacy::by_start`] has. (With `keep_order`; else none.)
    ordered: Vec<Option<BTreeSet<(u64, K)>>>,
    /// The same without `keep_order`, as of the last wide query; `wide_dirty`:
    /// the classes changed since.
    wide_sorted: Vec<Vec<(u64, K)>>,
    wide_dirty: u128,
}

impl<K, T> Default for RangedFast<K, T> {
    fn default() -> Self {
        Self::new(crate::perf_flags::stage_ranged_ordered())
    }
}

impl<K, T> RangedFast<K, T> {
    fn new(keep_order: bool) -> Self {
        Self {
            by_id: HashMap::default(),
            near_ids: HashMap::default(),
            class_counts: [0; 65],
            non_empty: 0,
            keep_order,
            ordered: Vec::new(),
            wide_sorted: Vec::new(),
            wide_dirty: 0,
        }
    }
}

impl<K: Copy + Ord + std::hash::Hash + Default, T> RangedFast<K, T> {
    #[inline]
    fn block_of(class: usize, at: u64) -> u64 {
        at.checked_shr(class as u32).unwrap_or(0)
    }

    #[inline]
    fn add_to_blocks(&mut self, id: K, from: u64, to: u64) {
        let class = RangedLegacy::<K, T>::class(from, to);
        let (first, last) = RangedLegacy::<K, T>::blocks(class, from, to);
        for block in first..=last {
            match self.near_ids.entry((class, block)) {
                std::collections::hash_map::Entry::Vacant(v) => {
                    v.insert(SmallIds::One(id));
                }
                std::collections::hash_map::Entry::Occupied(mut o) => {
                    o.get_mut().push(id);
                }
            }
        }
        self.class_counts[class] += 1;
        self.non_empty |= 1u128 << class;
        self.wide_dirty |= 1u128 << class;
        if let Some(Some(ordered)) = self.ordered.get_mut(class) {
            ordered.insert((from, id));
        }
    }

    #[inline]
    fn remove_from_blocks(&mut self, id: K, from: u64, to: u64) {
        let class = RangedLegacy::<K, T>::class(from, to);
        let (first, last) = RangedLegacy::<K, T>::blocks(class, from, to);
        for block in first..=last {
            if let std::collections::hash_map::Entry::Occupied(mut o) = self.near_ids.entry((class, block))
                && o.get_mut().remove(id)
            {
                o.remove();
            }
        }
        self.class_counts[class] -= 1;
        if self.class_counts[class] == 0 {
            self.non_empty &= !(1u128 << class);
            if let Some(w) = self.wide_sorted.get_mut(class) {
                w.clear();
            }
        }
        self.wide_dirty |= 1u128 << class;
        if let Some(Some(ordered)) = self.ordered.get_mut(class) {
            ordered.remove(&(from, id));
        }
    }

    fn insert(&mut self, id: K, with: T, from: u64, to: u64) -> Option<T> {
        match self.by_id.entry(id) {
            std::collections::hash_map::Entry::Occupied(mut o) => {
                let entry = o.get_mut();
                if entry.1 == from && entry.2 == to {
                    return Some(std::mem::replace(&mut entry.0, with));
                }
                let (old_with, old_from, old_to) = o.insert((with, from, to));
                self.remove_from_blocks(id, old_from, old_to);
                self.add_to_blocks(id, from, to);
                Some(old_with)
            }
            std::collections::hash_map::Entry::Vacant(v) => {
                v.insert((with, from, to));
                self.add_to_blocks(id, from, to);
                None
            }
        }
    }

    fn remove(&mut self, id: K) -> Option<T> {
        let (with, from, to) = self.by_id.remove(&id)?;
        self.remove_from_blocks(id, from, to);
        Some(with)
    }

    fn meeting(&mut self, start: u64, end: u64, mut f: impl FnMut(K, &T)) -> (u64, u64) {
        const FEW: u64 = 4;
        let (mut looked, mut searched) = (0, 0);
        let mut mask = self.non_empty;
        while mask != 0 {
            let class = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let (first, last) = RangedLegacy::<K, T>::blocks(class, start, end);
            if last - first < FEW {
                let mut hit_any = false;
                for block in first..=last {
                    let Some(bucket) = self.near_ids.get(&(class, block)) else {
                        continue;
                    };
                    if !hit_any {
                        hit_any = true;
                        searched += 1;
                    }
                    let mut visit = |id: K| {
                        if let Some((with, from, to)) = self.by_id.get(&id) {
                            // A range spanning two adjacent blocks `[b0, b0 + 1]`
                            // appears in both; visit it once on `block == first` or
                            // on its starting block `b0 == block`.
                            if block > first && Self::block_of(class, *from) != block {
                                return;
                            }
                            looked += 1;
                            if *from < end && start < *to {
                                f(id, with);
                            }
                        }
                    };
                    match bucket {
                        SmallIds::One(id) => visit(*id),
                        SmallIds::Many(ids) => {
                            for &id in ids {
                                visit(id);
                            }
                        }
                    }
                }
            } else if self.keep_order {
                searched += 1;
                if self.ordered.len() <= class {
                    self.ordered.resize_with(class + 1, || None);
                }
                let by_id = &self.by_id;
                let ordered = self.ordered[class].get_or_insert_with(|| {
                    by_id
                        .iter()
                        .filter(|(_, (_, from, to))| RangedLegacy::<K, T>::class(*from, *to) == class)
                        .map(|(&id, &(_, from, _))| (from, id))
                        .collect()
                });
                let reach = 1u64.checked_shl(class as u32).map_or(u64::MAX, |b| b - 1);
                for (_, id) in ordered.range((start.saturating_sub(reach), K::default())..(end, K::default())) {
                    looked += 1;
                    if let Some((with, _, to)) = by_id.get(id)
                        && start < *to
                    {
                        f(*id, with);
                    }
                }
            } else {
                searched += 1;
                if self.wide_dirty & (1u128 << class) != 0 {
                    if self.wide_sorted.len() <= class {
                        self.wide_sorted.resize_with(class + 1, Vec::new);
                    }
                    let wide = &mut self.wide_sorted[class];
                    wide.clear();
                    for (&id, &(_, from, to)) in &self.by_id {
                        if RangedLegacy::<K, T>::class(from, to) == class {
                            wide.push((from, id));
                        }
                    }
                    wide.sort_unstable();
                    self.wide_dirty &= !(1u128 << class);
                }
                let reach = 1u64.checked_shl(class as u32).map_or(u64::MAX, |b| b - 1);
                let min_from = start.saturating_sub(reach);
                if let Some(wide) = self.wide_sorted.get(class) {
                    let lo = wide.partition_point(|&(from, _)| from < min_from);
                    for &(from, id) in &wide[lo..] {
                        if from >= end {
                            break;
                        }
                        looked += 1;
                        if let Some((with, _, to)) = self.by_id.get(&id)
                            && start < *to
                        {
                            f(id, with);
                        }
                    }
                }
            }
        }
        (looked, searched)
    }

    #[cfg(any(feature = "diagnostics", test))]
    fn len(&self) -> usize {
        self.by_id.len()
    }
}
/// The table's kept views with a range: by entry index, with the generation
/// the view answers.
static RANGED: Mutex<Option<Ranged<u32, u32>>> = Mutex::new(None);
/// The same of [`PLACED_TABLE`]'s.
static RANGED_ENTRIES: Mutex<Option<Ranged<u32, u32>>> = Mutex::new(None);

/// Which records name which entries of [`PLACED_TABLE`].
#[derive(Default)]
struct Named {
    /// By the record's words (generation above, `i` below): the entry and
    /// the generation it was given out at.
    by_record: Map<(u32, u32)>,
    /// By the address the view names (a mip handle's value, for a view of
    /// one): the entries given out there, with their records' words.
    by_place: std::collections::BTreeMap<u64, Vec<(u32, u64)>>,
    free: Vec<u32>,
    /// Entries never given out start here.
    next: u32,
}
static NAMED: Mutex<Option<Named>> = Mutex::new(None);

/// The entry of [`PLACED_TABLE`] for the record words `key` of a view of
/// what lies at `place` (a placed texture, a mip handle, a piece of a
/// streamed buffer), given now if the record has none: its number and
/// generation. Called at the title's write of the
/// view; none when the table is full.
fn named(key: u64, place: u64) -> Option<(u32, u32)> {
    let mut named = NAMED.lock().unwrap_or_else(|e| e.into_inner());
    let named = named.get_or_insert_with(Named::default);
    if let Some(&found) = named.by_record.get(&key) {
        count(N::NamedAgain);
        return Some(found);
    }
    let i = match named.free.pop() {
        Some(i) => i,
        None => {
            let i = named.next;
            PLACED_TABLE.entry(i)?;
            named.next += 1;
            i
        }
    };
    let e = PLACED_TABLE.entry(i)?;
    // (Moved under this lock alone, here and in [`left`]: 1 at the first.)
    let generation = e.generation.load(Acquire).max(1);
    e.generation.store(generation, Release);
    named.by_record.insert(key, (i, generation));
    named.by_place.entry(place).or_default().push((i, key));
    count(N::Named);
    Some((i, generation))
}

/// What lay in `[start, end)` lies there no more (`crate::texevents`: the
/// registry's entries there removed, a mip handle released;
/// `crate::pieces`: a piece released): the entries of [`PLACED_TABLE`]
/// given out for views that begin there end. Their numbers are given
/// out again at another generation, so a record that still carries one
/// finds it ended and names its view by its words ([`take_placed`]). Takes
/// no lock a making holds: the view an entry holds goes at the next
/// [`sweep`], or when the entry's next view is made.
pub(crate) fn left(start: u64, end: u64) {
    let mut named = NAMED.lock().unwrap_or_else(|e| e.into_inner());
    let Some(named) = named.as_mut() else { return };
    for (_, records) in named.by_place.extract_if(start..end, |_, _| true) {
        for (i, key) in records {
            named.by_record.remove(&key);
            if let Some(e) = PLACED_TABLE.made(i) {
                // The generation first: a making that stores its view after
                // this looks at it again and clears what it stored
                // ([`take_entry`]).
                let generation = e.generation.load(Acquire);
                e.generation.store(if generation >= super::GENERATIONS { 1 } else { generation + 1 }, Release);
                if e.key.swap(0, AcqRel) != 0 {
                    moved_now();
                }
            }
            named.free.push(i);
            count(N::NamedEnded);
        }
    }
}

/// The kept views of placed memory, in [`SHARDS`] maps by the record's
/// hash. A record's map is locked while its view is made, so it is made
/// once.
const SHARDS: usize = 64;
const SHARED_FLAT_MAX: usize = 16;
type Map<T> = HashMap<u64, T, BuildHasherDefault<KeyHasher>>;

/// Per-shard map for [`SHARED`]: cache-line-aligned to eliminate cross-thread
/// false sharing, and backed by a tiny contiguous `Vec<(u64, Arc<Kept>)>`
/// up to [`SHARED_FLAT_MAX`] entries (avg ~3.9/shard in steady play) under
/// `XIAOHU_STAGE_LIVE_AND_SHARD_FAST` before spilling to `Map`.
enum SharedBucket {
    Empty,
    Flat(Vec<(u64, Arc<Kept>)>),
    Map(Map<Arc<Kept>>),
}

impl SharedBucket {
    const fn empty() -> Self {
        Self::Empty
    }

    #[inline]
    fn get(&self, key: &u64) -> Option<&Arc<Kept>> {
        match self {
            Self::Empty => None,
            Self::Flat(v) => v.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            Self::Map(m) => m.get(key),
        }
    }

    #[inline]
    fn insert(&mut self, key: u64, val: Arc<Kept>) -> Option<Arc<Kept>> {
        if !crate::perf_flags::stage_live_and_shard_fast() {
            if matches!(self, Self::Empty) {
                *self = Self::Map(Map::default());
            }
            if let Self::Flat(v) = self {
                let mut m = Map::with_capacity_and_hasher(v.len() + 1, BuildHasherDefault::default());
                for (k, existing) in v.drain(..) {
                    m.insert(k, existing);
                }
                *self = Self::Map(m);
            }
            if let Self::Map(m) = self {
                return m.insert(key, val);
            }
        }
        match self {
            Self::Empty => {
                let mut v = Vec::with_capacity(8);
                v.push((key, val));
                *self = Self::Flat(v);
                None
            }
            Self::Flat(v) => {
                for (k, existing) in v.iter_mut() {
                    if *k == key {
                        return Some(std::mem::replace(existing, val));
                    }
                }
                if v.len() < SHARED_FLAT_MAX {
                    v.push((key, val));
                    return None;
                }
                let mut m = Map::with_capacity_and_hasher(v.len() * 2, BuildHasherDefault::default());
                for (k, existing) in v.drain(..) {
                    m.insert(k, existing);
                }
                let prev = m.insert(key, val);
                *self = Self::Map(m);
                prev
            }
            Self::Map(m) => m.insert(key, val),
        }
    }

    #[inline]
    fn remove(&mut self, key: &u64) -> Option<Arc<Kept>> {
        match self {
            Self::Empty => None,
            Self::Flat(v) => v
                .iter()
                .position(|(k, _)| k == key)
                .map(|idx| v.swap_remove(idx).1),
            Self::Map(m) => m.remove(key),
        }
    }

    /// Moves into `gone` the views no list used for [`IDLE_FRAMES`] frames
    /// and no live list can name (`began`: [`oldest_began`]). One a change
    /// met goes though a list names it: that list was told, and nothing more
    /// will be. (So what it shows is let go as the last such list ends, not
    /// at the sweep after: the resources of a replaced pool are its.)
    fn drain_idle(&mut self, now: u64, began: u64, gone: &mut Vec<Arc<Kept>>) {
        let idle = |view: &Kept| {
            let used = view.used.load(Relaxed);
            used + IDLE_FRAMES < now && (used < began || view.met.load(Acquire))
        };
        match self {
            Self::Empty => {}
            Self::Flat(v) => {
                let mut i = 0;
                while i < v.len() {
                    if idle(&v[i].1) {
                        gone.push(v.swap_remove(i).1);
                    } else {
                        i += 1;
                    }
                }
            }
            Self::Map(m) => {
                let idle: Vec<u64> = m
                    .iter()
                    .filter(|(_, view)| idle(view))
                    .map(|(key, _)| *key)
                    .collect();
                gone.extend(idle.iter().filter_map(|key| m.remove(key)));
            }
        }
    }

    #[cfg(feature = "diagnostics")]
    fn len(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Flat(v) => v.len(),
            Self::Map(m) => m.len(),
        }
    }

    #[cfg(feature = "diagnostics")]
    fn for_each_value(&self, mut f: impl FnMut(&Arc<Kept>)) {
        match self {
            Self::Empty => {}
            Self::Flat(v) => {
                for (_, k) in v {
                    f(k);
                }
            }
            Self::Map(m) => {
                for k in m.values() {
                    f(k);
                }
            }
        }
    }
}

#[repr(align(64))]
struct SharedShard(Mutex<SharedBucket>);

static SHARED: [SharedShard; SHARDS] = [const { SharedShard(Mutex::new(SharedBucket::empty())) }; SHARDS];
/// The views of [`SHARED`] with a range: by the record's words, with the
/// view. A view is put here and taken out with its map locked, where it is
/// put into and taken out of the map (the map's lock first, then this one;
/// [`changed`] takes this one alone). A view taken out is let go once this
/// lock is let go, after it ended out of its map ([`retire`]).
static RANGED_PLACED: Mutex<Option<Ranged<u64, Arc<Kept>>>> = Mutex::new(None);

/// Takes the view kept under record words `key` out of [`RANGED_PLACED`],
/// for the caller to let go. Called with the record's map locked.
fn unranged(key: u64) -> Option<Arc<Kept>> {
    RANGED_PLACED.lock().unwrap_or_else(|e| e.into_inner()).as_mut()?.remove(key)
}

/// The map of [`SHARED`] the record `key` is in.
#[inline]
fn shard(key: u64) -> &'static Mutex<SharedBucket> {
    let mut h = KeyHasher::default();
    h.write_u64(key);
    &SHARED[(h.finish() >> 40) as usize & (SHARDS - 1)].0
}

/// Diagnostics: where the memory `[start, end)` of a placed buffer view
/// lies, by whose lifetime it has in the title: 0 the transient pool (a
/// page is used again only once the GPU passed the submission that
/// released it), 1 elsewhere in the graphics heap (`heap`, its runs: the
/// frame heaps, dead at the flip that selects their buffer again, and the
/// pools and record regions beside them, which stay), 2 anywhere else
/// (buffer objects' memory, streamed data).
#[cfg(feature = "diagnostics")]
fn memory_class(heap: &[(u64, u64)], (start, end): (u64, u64)) -> usize {
    if crate::regions::in_execute_read(start as usize, (end - start) as usize) {
        0
    } else if within(heap, start, end) {
        1
    } else {
        2
    }
}

/// Whether `[start, end)` lies in one of `runs`.
fn within(runs: &[(u64, u64)], start: u64, end: u64) -> bool {
    runs.iter().any(|&(from, to)| start >= from && end <= to)
}

/// What a record's slot is, found with no lookup: its heap slot, whether
/// it views a texture.
#[derive(Clone, Copy)]
pub(crate) struct Quick {
    pub(crate) index: u32,
    pub(crate) texture: bool,
    /// The slot was carried in the record (else the table answered).
    pub(crate) carried: bool,
}

/// The slot of the view record `r` names, if a kept view of the table
/// answers for it or it carries the slot of a view of per-frame memory
/// whose set still has it: one load each. (A bind whose list named the
/// slot already names it so; the first use in a list asks [`take`].)
pub(crate) fn quick(r: &Record) -> Option<Quick> {
    match r.generation >> KIND_SHIFT {
        0 => {
            let key = entry_made(r.i)?.key.load(Acquire);
            let flags = (key >> 32) as u32;
            answers(key, r.generation).then_some(Quick {
                index: key as u32,
                texture: flags & TEXTURE != 0,
                carried: false,
            })
        }
        PLACED | MIP => {
            if r.generation >> KIND_SHIFT == PLACED
                && let Some(c) = carried(r)
            {
                return Some(Quick { index: c.index, texture: false, carried: true });
            }
            let (i, generation) = carried_entry(r)?;
            let key = PLACED_TABLE.made(i)?.key.load(Acquire);
            let flags = (key >> 32) as u32;
            answers(key, generation).then_some(Quick {
                index: key as u32,
                texture: flags & TEXTURE != 0,
                carried: false,
            })
        }
        _ => None,
    }
}

/// Result of [`probe`]: carries both the [`Quick`] slot summary and the
/// already-loaded table entry/key or carried slot so a caller that misses
/// `Seen::ready` can resolve the [`Taken`] view without re-indexing `TABLE`/
/// `PLACED_TABLE`, re-verifying `carried`, or re-loading `Entry::key`.
pub(crate) struct Probe {
    pub(crate) quick: Quick,
    kind: ProbeKind,
}

enum ProbeKind {
    Kept { entry: &'static Entry, key: u64 },
    Carried(Carried),
    PlacedEntry { entry: &'static Entry, key: u64, generation: u32 },
}

/// Combined [`quick`] probe that retains the resolved entry/key for
/// [`resolve_probed`].
#[inline]
pub(crate) fn probe(r: &Record) -> Option<Probe> {
    match r.generation >> KIND_SHIFT {
        0 => {
            let entry = entry_made(r.i)?;
            let key = entry.key.load(Acquire);
            let flags = (key >> 32) as u32;
            answers(key, r.generation).then_some(Probe {
                quick: Quick {
                    index: key as u32,
                    texture: flags & TEXTURE != 0,
                    carried: false,
                },
                kind: ProbeKind::Kept { entry, key },
            })
        }
        PLACED | MIP => {
            if r.generation >> KIND_SHIFT == PLACED
                && let Some(c) = carried(r)
            {
                return Some(Probe {
                    quick: Quick { index: c.index, texture: false, carried: true },
                    kind: ProbeKind::Carried(c),
                });
            }
            let (i, generation) = carried_entry(r)?;
            let entry = PLACED_TABLE.made(i)?;
            let key = entry.key.load(Acquire);
            let flags = (key >> 32) as u32;
            answers(key, generation).then_some(Probe {
                quick: Quick {
                    index: key as u32,
                    texture: flags & TEXTURE != 0,
                    carried: false,
                },
                kind: ProbeKind::PlacedEntry { entry, key, generation },
            })
        }
        _ => None,
    }
}

/// Completes a [`probe`] hit into a [`Taken`] view using the already-loaded
/// entry and key (`touch_used` true for [`take`], false for [`find`]). Returns
/// `None` if a concurrent replacement invalidated the entry between loads, in
/// which case the caller falls back to [`take`] / [`find`].
#[inline]
pub(crate) fn resolve_probed(probe: &Probe, r: &Record, live: &Live, touch_used: bool) -> Option<Taken> {
    debug_assert!(live.serial() != 0, "a staged view resolved for a list not live");
    let fast_layout = crate::perf_flags::stage_kept_layout();
    match &probe.kind {
        ProbeKind::Kept { entry, key } => {
            let kept = if fast_layout {
                kept_answering_probed(entry, *key, r.generation, None)?
            } else {
                kept_answering(entry, *key, r.generation, None)?
            };
            if touch_used {
                touch(&entry.used, now());
            }
            Some(Taken { shows: Shows::Kept(kept), found: Found::Table, made: false })
        }
        ProbeKind::Carried(c) => take_carried(c),
        ProbeKind::PlacedEntry { entry, key, generation } => {
            let words = u64::from(r.generation) << 32 | u64::from(r.i);
            let kept = if fast_layout {
                kept_answering_probed(entry, *key, *generation, Some(words))?
            } else {
                kept_answering(entry, *key, *generation, Some(words))?
            };
            if touch_used {
                touch(&entry.used, now());
            }
            Some(Taken { shows: Shows::Kept(kept), found: Found::Table, made: false })
        }
    }
}

/// A slot carried in a record ([`carry`]).
struct Carried {
    index: u32,
    slot: u32,
    serial: u64,
    /// Its view's place in the set (below [`FRAMED_MOST`]).
    position: u32,
}

/// The words a record carries for a view of per-frame memory: its staging
/// slot, its set's serial (two words), its place in the set, and a check of
/// them all with the record's own.
#[inline]
fn carried_words(r: &Record, c: &Carried) -> [u32; 5] {
    let words = [c.slot, c.serial as u32, (c.serial >> 32) as u32, c.position];
    let mut h = KeyHasher::default();
    h.write_u64(u64::from(r.generation) << 32 | u64::from(r.i));
    h.write_u64(u64::from(words[0]) | u64::from(words[1]) << 32);
    h.write_u64(u64::from(words[2]) | u64::from(words[3]) << 32);
    [words[0], words[1], words[2], words[3], (h.finish() >> 32) as u32 | 1]
}

/// The place a record carries for an entry of [`PLACED_TABLE`] in place of
/// a slot: the words before it are the entry's number and its generation.
/// Above a set's places.
const ENTRY: u32 = 0xFFFF_FE00;

/// The words a record carries for entry `i` of [`PLACED_TABLE`] at
/// `generation`, in the form of [`carried_words`].
fn entry_words(r: &Record, i: u32, generation: u32) -> [u32; 5] {
    carried_words(r, &Carried { index: 0, slot: i, serial: u64::from(generation), position: ENTRY })
}

/// The entry of [`PLACED_TABLE`] record `r` carries and its generation, if
/// it carries one.
fn carried_entry(r: &Record) -> Option<(u32, u32)> {
    let [i, generation, hi, position, check] = r.carried;
    if check == 0 || position != ENTRY || hi != 0 {
        return None;
    }
    (entry_words(r, i, generation)[4] == check).then_some((i, generation))
}

/// The place a record carries for bytes of the fed heap in place of a
/// slot: the words before it are their length and their address.
const BYTES: u32 = 0xFFFF_FD00;

/// The words a record carries for a view of the `len` bytes at `at` of the
/// fed heap (`super::host::fed_bytes`), in the form of [`carried_words`].
#[inline]
fn bytes_words(r: &Record, at: u64, len: u32) -> [u32; 5] {
    carried_words(r, &Carried { index: 0, slot: len, serial: at, position: BYTES })
}

/// The bytes of the fed heap record `r` carries, their address and length,
/// if it carries any: a list names them by their place in the heap view
/// (`crate::draw`, `xiaohu_shader::emit::BYTES_IN_HEAP`).
pub(crate) fn carried_bytes(r: &Record) -> Option<(u64, u32)> {
    let [len, lo, hi, position, check] = r.carried;
    if check == 0 || position != BYTES {
        return None;
    }
    let at = u64::from(lo) | u64::from(hi) << 32;
    (bytes_words(r, at, len)[4] == check).then_some((at, len))
}

/// The slot record `r` carries, if it carries one whose set has it still.
fn carried(r: &Record) -> Option<Carried> {
    let [slot, lo, hi, position, check] = r.carried;
    if check == 0 || position == ENTRY || position == BYTES {
        return None;
    }
    let heap = heap()?;
    let c = Carried {
        index: heap.base.checked_add(slot)?,
        slot,
        serial: u64::from(lo) | u64::from(hi) << 32,
        position,
    };
    if carried_words(r, &c)[4] != check || c.serial == 0 {
        return None;
    }
    (heap.owner.get(slot as usize)?.load(Acquire) == c.serial).then_some(c)
}

/// Diagnostics: whether heap slot `index` is a slot of the sets' whose set
/// ended and which still waits with its view (its owner cleared by
/// [`FrameSet`]'s drop, its view not yet let go by [`Ended`]'s): it waits
/// until no list live at the end is live ([`retire`]), so a list live
/// since before reads the same view at it.
#[cfg(feature = "diagnostics")]
pub(crate) fn of_ended_set(index: u32) -> bool {
    let Some(heap) = heap() else { return false };
    let Some(slot) = index.checked_sub(heap.base).map(|s| s as usize).filter(|&s| s < heap.owner.len()) else {
        return false;
    };
    heap.owner[slot].load(Acquire) == 0 && !heap.framed[slot].load(Acquire).is_null()
}

/// Whether heap slot `index` holds a view of per-frame memory: one its set
/// has, or one that waits for the lists that may name it ([`Ended`] takes the
/// view away only when the slot goes back).
pub(crate) fn framed_slot(index: u32) -> bool {
    heap().is_some_and(|heap| {
        index
            .checked_sub(heap.base)
            .and_then(|slot| heap.framed.get(slot as usize))
            .is_some_and(|framed| !framed.load(Acquire).is_null())
    })
}

/// The view of per-frame memory in heap slot `index`, for the list `live`,
/// which names the slot: if one is there, and of the memory record `r` names
/// (`XIAOHU_RECORDER_FAST_CHECK`: a slot given back and used again under the
/// list shows another's).
pub(crate) fn framed_at(index: u32, r: &Record, live: &Live) -> Option<Taken> {
    debug_assert!(live.serial() != 0, "a staged view looked at for a list not live");
    let heap = heap()?;
    let framed = heap.framed.get(index.checked_sub(heap.base)? as usize)?.load(Acquire).cast_const();
    if framed.is_null() {
        return None;
    }
    let of_record = view_at(r.i, r.generation).as_ref().and_then(range);
    (of_record == Some(live_ref(framed).range)).then(|| Taken::framed(framed, Found::Carried, false))
}

/// Whether one of the last changes told, of any memory, met `range`
/// (`XIAOHU_RECORDER_FAST_CHECK`: an answer looked at while its memory
/// changes).
pub(crate) fn met_lately(range: (u64, u64)) -> bool {
    const LATELY: u64 = 64;
    met_since(seq().saturating_sub(LATELY), range)
}

/// Where a staged slot was found.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Found {
    /// The kept views of table entries.
    Table,
    /// The record carried it.
    Carried,
    /// The binding thread's own views of per-frame memory, or the kept
    /// views of placed memory.
    Fallback,
}

/// A staged view's slot as a live list takes it ([`take`], [`find`]), and
/// what the view is. It is used within the bind that took it.
pub(crate) struct Taken {
    shows: Shows,
    /// Where it was found ([`Found`]); whether it was made now.
    pub(crate) found: Found,
    pub(crate) made: bool,
}

/// What a taken slot shows: a kept view or a view of per-frame memory by
/// where it lies, with no reference count taken. What a live list took is
/// let go only after the list ends ([`Live`]).
enum Shows {
    Kept(*const Kept),
    Framed(*const Framed),
}

/// The view at `p`, which a live list took ([`Shows`]).
fn live_ref<'a, T>(p: *const T) -> &'a T {
    // SAFETY: what a live list found is let go only after the list ends
    // (the module notes, "The order of lists"), and a [`Taken`] is used
    // within the bind that took it, while its list is live.
    unsafe { &*p }
}

/// Cache-line-0 summary of a [`Taken`] view for `draw::readable`
/// (`XIAOHU_STAGE_KEPT_LAYOUT`): avoids touching the cold 128-byte `View` field
/// on staged buffer views, null views, and no-op texture views.
#[cfg_attr(feature = "diagnostics", allow(dead_code))]
pub(crate) enum FastBuffer<'a> {
    Nothing,
    NoopTexture,
    Buffer(&'a Arc<crate::shadow::Shadow>, u64, u64),
    Fallback,
}

/// Lock-free handle to a [`Found::Fallback`] staged view cached per live
/// command list (`XIAOHU_RECORDER_FAST`).
///
/// Valid only while the [`Live`] that observed it remains live (`live.serial()`
/// unchanged): by [`Live`]'s contract, neither a `Kept` nor a `Framed`
/// retired after `live.serial()` can be dropped or have its slot reused until
/// after `live` ends.
#[derive(Clone, Copy)]
pub(crate) struct PlacedHandle {
    ptr: *const (),
    /// `0` for `Kept`, non-zero owner set serial for `Framed`.
    serial: u64,
    /// Staging `slot` for `Framed` (unused for `Kept`).
    slot: u32,
}

impl PlacedHandle {
    pub(crate) const fn empty() -> Self {
        Self { ptr: std::ptr::null(), serial: 0, slot: 0 }
    }
}

/// Validates and reconstructs a [`Taken`] from a cached [`PlacedHandle`]
/// without locking `SHARED` or `MINE` (`XIAOHU_RECORDER_FAST`).
///
/// # Safety
/// `handle` must have been produced by [`Taken::placed_handle`] while `live`
/// was already live with the same `live.serial()`, and `live` must still be
/// live (not ended).
#[inline]
pub(crate) unsafe fn resolve_placed_handle(
    handle: PlacedHandle,
    live: &Live,
    touch_used: bool,
) -> Option<Taken> {
    debug_assert!(live.serial() != 0, "resolve_placed_handle requires a live list");
    if handle.ptr.is_null() {
        return None;
    }
    if handle.serial == 0 {
        let ptr = handle.ptr.cast::<Kept>();
        let k: &Kept = live_ref(ptr);
        if k.met.load(Acquire) || !kept_view_usable(k.store_ready) {
            return None;
        }
        if touch_used {
            touch(&k.used, now());
        }
        Some(Taken { shows: Shows::Kept(ptr), found: Found::Fallback, made: false })
    } else {
        let heap = heap()?;
        if heap.owner.get(handle.slot as usize)?.load(Acquire) != handle.serial {
            return None;
        }
        let ptr = handle.ptr.cast::<Framed>();
        if !kept_view_usable(live_ref(ptr).store_ready) {
            return None;
        }
        Some(Taken { shows: Shows::Framed(ptr), found: Found::Fallback, made: false })
    }
}

impl Taken {
    fn kept(kept: &Arc<Kept>, found: Found, made: bool) -> Self {
        Taken { shows: Shows::Kept(Arc::as_ptr(kept)), found, made }
    }

    fn framed(framed: *const Framed, found: Found, made: bool) -> Self {
        Taken { shows: Shows::Framed(framed), found, made }
    }

    /// Cache-line-0 check for `draw::readable` (`XIAOHU_STAGE_KEPT_LAYOUT`).
    #[inline]
    #[cfg_attr(feature = "diagnostics", allow(dead_code))]
    pub(crate) fn fast_buffer_answer(&self) -> FastBuffer<'_> {
        match &self.shows {
            Shows::Kept(k) => {
                let k: &Kept = live_ref(*k);
                if k.is_nothing {
                    return FastBuffer::Nothing;
                }
                if k.is_noop_texture {
                    return FastBuffer::NoopTexture;
                }
                if k.is_buffer_only
                    && let Some((copy, at, len)) = &k.resolved
                {
                    return FastBuffer::Buffer(copy, *at, *len);
                }
                FastBuffer::Fallback
            }
            Shows::Framed(f) => {
                let f: &Framed = live_ref(*f);
                if let Some((copy, at, len)) = &f.resolved {
                    FastBuffer::Buffer(copy, *at, *len)
                } else {
                    FastBuffer::Fallback
                }
            }
        }
    }

    /// Cache-line-0 texture check (`XIAOHU_LIST_ENTRY_FAST`): avoids touching
    /// the cold 128-byte `Kept::view` field on staged fallback.
    #[inline]
    pub(crate) fn is_texture(&self) -> bool {
        match &self.shows {
            Shows::Kept(k) => live_ref(*k).is_texture,
            Shows::Framed(_) => false,
        }
    }

    /// Cache-line-0 check for staged texture views with no host-tracked copy,
    /// alias, twin, or placed target (`XIAOHU_RECORDER_FAST`).
    #[inline]
    pub(crate) fn is_noop_texture(&self) -> bool {
        match &self.shows {
            Shows::Kept(k) => live_ref(*k).is_noop_texture,
            Shows::Framed(_) => false,
        }
    }

    /// Extracts a lock-free [`PlacedHandle`] for caching in per-`draw::State`
    /// `PlacedCache` (`XIAOHU_RECORDER_FAST`) when this view came from
    /// [`Found::Fallback`] (`SHARED` or `Mine::fallback`).
    #[inline]
    pub(crate) fn placed_handle(&self) -> Option<PlacedHandle> {
        if !matches!(self.found, Found::Fallback) {
            return None;
        }
        match self.shows {
            Shows::Kept(ptr) => {
                let k = live_ref(ptr);
                if k.met.load(Acquire) {
                    return None;
                }
                Some(PlacedHandle { ptr: ptr.cast(), serial: 0, slot: 0 })
            }
            Shows::Framed(ptr) => {
                let f = live_ref(ptr);
                let serial = heap()?.owner.get(f.slot as usize)?.load(Acquire);
                if serial == 0 {
                    return None;
                }
                Some(PlacedHandle { ptr: ptr.cast(), serial, slot: f.slot })
            }
        }
    }

    /// The slot's index in the shader-visible view heap, which a list
    /// names.
    pub(crate) fn index(&self) -> u32 {
        match &self.shows {
            Shows::Kept(k) => live_ref(*k).staged.index,
            Shows::Framed(f) => live_ref(*f).index,
        }
    }

    pub(crate) fn view(&self) -> &View {
        match &self.shows {
            Shows::Kept(k) => &live_ref(*k).view,
            Shows::Framed(f) => &live_ref(*f).view,
        }
    }

    /// Its resolved copy, if it has one.
    pub(crate) fn answer(&self) -> Option<Answer<'_>> {
        fn r((copy, at, len): &Resolved) -> (&Arc<crate::shadow::Shadow>, u64, u64) {
            (copy, *at, *len)
        }
        match &self.shows {
            Shows::Kept(k) => {
                let k: &Kept = live_ref(*k);
                k.resolved.as_ref().zip(k.range).map(|(c, range)| (r(c), k.stamp, range))
            }
            Shows::Framed(f) => {
                let f: &Framed = live_ref(*f);
                f.resolved.as_ref().map(|c| (r(c), f.stamp, f.range))
            }
        }
    }

    /// The addresses whose changes end the view, if it is kept by any.
    pub(crate) fn range(&self) -> Option<(u64, u64)> {
        match &self.shows {
            Shows::Kept(k) => live_ref(*k).range,
            Shows::Framed(f) => Some(live_ref(*f).range),
        }
    }

    /// Of a texture view, what a use of it finds it to be, if its making
    /// kept that ([`Kept::texture`]).
    pub(crate) fn texture(&self) -> Option<&super::host::TextureUse> {
        match &self.shows {
            Shows::Kept(k) => live_ref(*k).texture.as_ref(),
            Shows::Framed(_) => None,
        }
    }

    /// Diagnostics: what the making of the view noted
    /// (`crate::nullviews::last`; 0: nothing).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn why(&self) -> u8 {
        match &self.shows {
            Shows::Kept(k) => live_ref(*k).staged.why,
            Shows::Framed(f) => live_ref(*f).why,
        }
    }

    #[cfg(test)]
    pub(crate) fn test_kept(
        key: u64,
        index: u32,
        is_texture: bool,
        is_noop_texture: bool,
        view: View,
    ) -> Arc<Kept> {
        Arc::new(Kept {
            key,
            staged: Staged {
                slot: 0,
                index,
                resource: None,
                #[cfg(feature = "diagnostics")]
                why: 0,
            },
            resolved: None,
            is_nothing: false,
            is_buffer_only: false,
            is_texture,
            is_noop_texture,
            store_ready: true,
            texture: is_noop_texture.then(|| super::host::TextureUse {
                placed: None,
                side: super::host::TextureSide::default(),
            }),
            range: None,
            stamp: 0,
            met: AtomicBool::new(false),
            used: AtomicU64::new(0),
            view,
        })
    }

    #[cfg(test)]
    pub(crate) fn from_test_kept(kept: &Arc<Kept>, found: Found) -> Self {
        Self::kept(kept, found, false)
    }

    #[cfg(test)]
    pub(crate) fn mark_test_kept_met(kept: &Kept) {
        kept.met.store(true, Release);
    }
}

/// What a record's entry of a table's list is.
pub(crate) enum Got {
    /// A staged view.
    Staged(Taken),
    /// A view to make at a single slot of the list's (no staging slot).
    Direct(View),
    /// A view the host refused: a null view of its kind at a single slot.
    Refused(View),
    /// No view: the null slot.
    Gone,
    /// A view the list makes itself: a constant buffer view (its memory is
    /// the draw's own), or a sampler.
    Other(View),
}

/// The entry of a table's list for record `r` (no constant buffer view:
/// those are the draw's): its staged view, found or made now, for the list
/// `live`, which is live ([`Live::begin`]): what it gives stands until that
/// list ends. Nothing is taken for the list: no lock of what is found, no
/// reference count.
pub(crate) fn take(r: &Record, live: &Live) -> Got {
    debug_assert!(live.serial() != 0, "a staged view taken for a list not live");
    match r.generation >> KIND_SHIFT {
        0 => take_kept(r.i, r.generation),
        PLACED => {
            if let Some(c) = carried(r)
                && let Some(taken) = take_carried(&c)
            {
                return Got::Staged(taken);
            }
            take_entry(r, true)
        }
        MIP => take_entry(r, true),
        _ => Got::Gone,
    }
}

/// The staged view record `r` names, if there is one now; none made. For
/// the list `live`, as [`take`].
pub(crate) fn find(r: &Record, live: &Live) -> Option<Taken> {
    debug_assert!(live.serial() != 0, "a staged view found for a list not live");
    match r.generation >> KIND_SHIFT {
        0 => {
            let e = entry_made(r.i)?;
            let kept = kept_answering(e, e.key.load(Acquire), r.generation, None)?;
            Some(Taken { shows: Shows::Kept(kept), found: Found::Table, made: false })
        }
        PLACED => match carried(r).and_then(|c| take_carried(&c)) {
            Some(taken) => Some(taken),
            None => match take_entry(r, false) {
                Got::Staged(taken) => Some(taken),
                _ => None,
            },
        },
        MIP => match take_entry(r, false) {
            Got::Staged(taken) => Some(taken),
            _ => None,
        },
        _ => None,
    }
}

/// The view of per-frame memory in carried slot `c` of a record, whose
/// set had it at [`carried`]'s look. That look was a live list's: the slot
/// and the view there stay until the list ends ([`Live`]), so the view
/// found by the slot ([`Heap::framed`], stored before the owner) is the
/// set's.
fn take_carried(c: &Carried) -> Option<Taken> {
    let heap = heap()?;
    let framed = heap.framed.get(c.slot as usize)?.load(Acquire).cast_const();
    (!framed.is_null() && live_ref(framed).slot == c.slot
        && kept_view_usable(live_ref(framed).store_ready))
        .then(|| Taken::framed(framed, Found::Carried, false))
}

/// The frame number a use is noted at.
fn now() -> u64 {
    crate::frame::current() + 1
}

/// A use at frame `now` noted in `used`: written only if it is a later
/// frame's, so a view's word is written once a frame, not at every use, and
/// never goes back (a thread that records for another frame has another
/// count, and the sweep takes the word for the last use: [`oldest_began`]).
fn touch(used: &AtomicU64, now: u64) {
    if used.load(Relaxed) < now {
        used.fetch_max(now, Relaxed);
    }
}

/// A second lookup can race a change of copy. Only trust a non-uploaded
/// answer if it is the resource the descriptor actually shows.
fn store_ready_for_view(view: &View, resource: &super::host::Kept, resolved: Option<&Resolved>) -> bool {
    !matches!(view, View::Unordered(..) | View::Placed(true, ..))
        || crate::draw::shader_stores()
        || resolved.is_some_and(|(copy, _, _)| !copy.uploaded() && resource.as_ref() == Some(&copy.buffer))
}

/// Give the test buffer the same table entry a streamed piece carries.
#[cfg(test)]
pub(crate) fn name_test_piece(handle: u64, place: u64) {
    let r = super::staged_record(handle).unwrap();
    let (entry, generation) = named(u64::from(r.generation) << 32 | u64::from(r.i), place).unwrap();
    super::write_words(handle, r.i, r.generation, Some(entry_words(&r, entry, generation)));
}

/// Eviction retires the newly made slot while the recording list still holds it.
#[cfg(test)]
pub(crate) fn retired_store_slot(index: u32, mirror: &crate::shadow::Shadow) -> bool {
    let order = ORDER.lock().unwrap_or_else(|e| e.into_inner());
    order.ended.iter().any(|(_, ended)| {
        matches!(ended, Ended::Kept(k) if k.staged.index == index && k.store_ready
            && k.staged.resource.as_ref() == Some(&mirror.buffer))
    })
}

fn kept_view_usable(store_ready: bool) -> bool {
    store_ready || !crate::draw::shader_stores()
}

/// Whether kept view `k` is the one an entry whose key is `key` answers
/// with for records of `generation` (`words`: of an entry of
/// [`PLACED_TABLE`], the record's words, whose view it must be).
fn kept_answers(k: &Kept, key: u64, generation: u32, words: Option<u64>) -> bool {
    answers(key, generation)
        && k.staged.index == key as u32
        && kept_view_usable(k.store_ready)
        && match words {
            Some(words) => k.key == words,
            None => (k.key >> 32) as u32 == generation,
        }
}

/// The kept view entry `e` answers with, its key being `key`, as
/// [`kept_answers`]: read from the entry's place for it ([`Entry::view`])
/// with no lock. For a live list's look ([`take`], [`find`]): a view whose
/// place it read is let go only after it ends.
fn kept_answering(e: &Entry, key: u64, generation: u32, words: Option<u64>) -> Option<*const Kept> {
    if !answers(key, generation) {
        return None;
    }
    let kept = e.view.load(Acquire).cast_const();
    (!kept.is_null() && kept_answers(live_ref(kept), key, generation, words)).then_some(kept)
}

/// Fast path for [`resolve_probed`]: `probe()` already verified
/// `answers(key, generation)`, so only `staged.index` and `Kept::key` (both in
/// cache line 0) need checking (`XIAOHU_STAGE_KEPT_LAYOUT`).
#[inline]
fn kept_answering_probed(e: &Entry, key: u64, generation: u32, words: Option<u64>) -> Option<*const Kept> {
    let kept = e.view.load(Acquire).cast_const();
    if kept.is_null() {
        return None;
    }
    let k = live_ref(kept);
    let key_ok = match words {
        Some(w) => k.key == w,
        None => (k.key >> 32) as u32 == generation,
    };
    (k.staged.index == key as u32 && kept_view_usable(k.store_ready) && key_ok).then_some(kept)
}

/// Puts `kept`, made under entry `e`'s lock (`held`), in the entry under
/// key `new`: its place first, then the key, so a bind that reads the key
/// finds the place. The view it replaces, if any: it answers no more once
/// this returns, and the caller retires it ([`retire`]).
fn put_kept(e: &Entry, held: &mut Option<Arc<Kept>>, kept: &Arc<Kept>, new: u64, now: u64) -> Option<Arc<Kept>> {
    let old = held.replace(kept.clone());
    e.view.store(Arc::as_ptr(kept).cast_mut(), Release);
    e.used.store(now, Relaxed);
    let was = e.key.swap(new, AcqRel);
    if was != 0 && was != new {
        moved_now();
    }
    old
}

/// The kept view of table entry `i` at `generation`, found or made now.
fn take_kept(i: u32, generation: u32) -> Got {
    let now = now();
    let Some(e) = entry(i) else {
        // Past the table: made at a single slot of the list's.
        return match view_at(i, generation) {
            Some(view) if is_other(&view) => Got::Other(view),
            Some(view) => {
                count(N::Direct);
                Got::Direct(view)
            }
            None => Got::Gone,
        };
    };
    if let Some(kept) = kept_answering(e, e.key.load(Acquire), generation, None) {
        touch(&e.used, now);
        return Got::Staged(Taken { shows: Shows::Kept(kept), found: Found::Table, made: false });
    }
    // Made here, under the entry's lock (once, whoever asks meanwhile).
    let mut held = e.kept.lock().unwrap_or_else(|e| e.into_inner());
    let key = e.key.load(Acquire);
    if let Some(kept) = held.as_ref().filter(|k| kept_answers(k, key, generation, None)) {
        touch(&e.used, now);
        return Got::Staged(Taken::kept(kept, Found::Table, false));
    }
    let Some(view) = view_at(i, generation) else {
        count(N::Gone);
        return Got::Gone;
    };
    if is_other(&view) {
        return Got::Other(view);
    }
    let kept = match make_kept(view, u64::from(generation) << 32 | u64::from(i)) {
        Ok(kept) => kept,
        Err(got) => return got,
    };
    let mut flags = 0;
    if super::host::is_texture_view(&kept.view) {
        flags |= TEXTURE;
    }
    let new = u64::from(generation | flags) << 32 | u64::from(kept.staged.index);
    let old = {
        let mut ranged = RANGED.lock().unwrap_or_else(|e| e.into_inner());
        let ranged = ranged.get_or_insert_with(Ranged::default);
        // A change told while it was made (after the stamp) that meets it:
        // this bind uses it, no other finds it, and it ends now, counted as
        // moved ([`MOVED`]: the list that takes its word is taken again at
        // its next bind). (A change told after this look finds it in
        // `ranged` and clears the key.)
        if kept.range.is_some_and(|range| SEQ.load(SeqCst) != kept.stamp && met_since(kept.stamp, range)) {
            moved_now();
            count(N::MetWhileMade);
            retire(Ended::Kept(kept.clone()));
            return Got::Staged(Taken::kept(&kept, Found::Table, true));
        }
        match kept.range {
            Some((start, end)) => ranged.insert(i, generation, start, end),
            None => ranged.remove(i),
        };
        put_kept(e, &mut held, &kept, new, now)
    };
    drop(held);
    if let Some(old) = old {
        retire(Ended::Kept(old));
    }
    // Its resource released while it was made (`forgot` found its key
    // not yet there): forgotten here.
    if view_at(i, generation).is_none() && e.key.compare_exchange(new, 0, AcqRel, Relaxed).is_ok() {
        moved_now();
    }
    Got::Staged(Taken::kept(&kept, Found::Table, true))
}

/// The staged view of placed record `r`, which carries no slot of a view of
/// per-frame memory: the kept view of the entry it carries
/// ([`PLACED_TABLE`]), found, or with `make` made now, as [`take_kept`]
/// does a table entry's; by the record's words ([`take_placed`]) if it
/// carries no entry or one that ended.
fn take_entry(r: &Record, make: bool) -> Got {
    let Some((i, generation)) = carried_entry(r) else {
        return take_placed(r.i, r.generation, make);
    };
    let Some(e) = PLACED_TABLE.made(i) else {
        return take_placed(r.i, r.generation, make);
    };
    let words = u64::from(r.generation) << 32 | u64::from(r.i);
    let now = now();
    if let Some(kept) = kept_answering(e, e.key.load(Acquire), generation, Some(words)) {
        touch(&e.used, now);
        return Got::Staged(Taken { shows: Shows::Kept(kept), found: Found::Table, made: false });
    }
    // Made here, under the entry's lock (once, whoever asks meanwhile).
    let mut held = e.kept.lock().unwrap_or_else(|e| e.into_inner());
    let key = e.key.load(Acquire);
    if let Some(kept) = held.as_ref().filter(|k| kept_answers(k, key, generation, Some(words))) {
        touch(&e.used, now);
        return Got::Staged(Taken::kept(kept, Found::Table, false));
    }
    // The entry ended since the record was written ([`left`]): the record
    // names its view by its words.
    if e.generation.load(Acquire) != generation {
        drop(held);
        count(N::NamedGone);
        return take_placed(r.i, r.generation, make);
    }
    if !make {
        return Got::Gone;
    }
    let Some(view) = view_at(r.i, r.generation) else {
        count(N::Gone);
        return Got::Gone;
    };
    let kept = match make_kept(view, words) {
        Ok(kept) => kept,
        Err(got) => return got,
    };
    let mut flags = 0;
    if super::host::is_texture_view(&kept.view) {
        flags |= TEXTURE;
    }
    let new = u64::from(generation | flags) << 32 | u64::from(kept.staged.index);
    let old = {
        let mut ranged = RANGED_ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
        let ranged = ranged.get_or_insert_with(Ranged::default);
        // A change told while it was made (after the stamp) that meets it:
        // this bind uses it, no other finds it, and it ends now, counted as
        // moved ([`MOVED`]: the list that takes its word is taken again at
        // its next bind). (A change told after this look finds it in
        // `ranged` and clears the key.)
        if kept.range.is_some_and(|range| SEQ.load(SeqCst) != kept.stamp && met_since(kept.stamp, range)) {
            moved_now();
            count(N::MetWhileMade);
            retire(Ended::Kept(kept.clone()));
            return Got::Staged(Taken::kept(&kept, Found::Table, true));
        }
        match kept.range {
            Some((start, end)) => ranged.insert(i, generation, start, end),
            None => ranged.remove(i),
        };
        put_kept(e, &mut held, &kept, new, now)
    };
    drop(held);
    if let Some(old) = old {
        retire(Ended::Kept(old));
    }
    // The entry ended while its view was made ([`left`] found its key not
    // yet there): forgotten here.
    if e.generation.load(Acquire) != generation && e.key.compare_exchange(new, 0, AcqRel, Relaxed).is_ok() {
        moved_now();
    }
    Got::Staged(Taken::kept(&kept, Found::Table, true))
}

/// Whether `view` is one the list makes itself ([`Got::Other`]).
fn is_other(view: &View) -> bool {
    matches!(view, View::Constant(..) | View::Sampler(_) | View::ConsoleSampler(_))
}

/// Seqlock-protected bounding box of `crate::regions::graphics_heap()` so
/// `take_placed` skips `MINE` TLS + mutex lock for placed textures and
/// addresses outside the graphics heap (`XIAOHU_BIND_TLS_HOIST`).
static HEAP_BOUNDS_LOCK: Mutex<()> = Mutex::new(());
static HEAP_BOUNDS_SEQ: AtomicU64 = AtomicU64::new(0);
static HEAP_BOUNDS_TOLD: AtomicU64 = AtomicU64::new(u64::MAX);
static HEAP_BOUNDS_LO: AtomicU64 = AtomicU64::new(u64::MAX);
static HEAP_BOUNDS_HI: AtomicU64 = AtomicU64::new(0);

fn publish_graphics_heap_bounds(told: u64, runs: &[(u64, u64)]) {
    let _g = HEAP_BOUNDS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (mut lo, mut hi) = (u64::MAX, 0u64);
    for &(start, end) in runs {
        lo = lo.min(start);
        hi = hi.max(end);
    }
    let seq = HEAP_BOUNDS_SEQ.load(Relaxed);
    // (The fence, not a `Release` store: that holds back what comes before
    // it, and the bounds could be written ahead of the odd count.)
    HEAP_BOUNDS_SEQ.store(seq.wrapping_add(1), Relaxed);
    std::sync::atomic::fence(Release);
    HEAP_BOUNDS_TOLD.store(told, Relaxed);
    HEAP_BOUNDS_LO.store(lo, Relaxed);
    HEAP_BOUNDS_HI.store(hi, Relaxed);
    HEAP_BOUNDS_SEQ.store(seq.wrapping_add(2), Release);
}

/// Returns `true` if `address` is provably outside the current graphics heap
/// bounding box without acquiring `MINE` TLS or its mutex.
#[inline]
fn address_outside_graphics_heap_fast(address: u64) -> bool {
    let seq1 = HEAP_BOUNDS_SEQ.load(Acquire);
    if seq1 == 0 || (seq1 & 1) != 0 {
        return false;
    }
    let told = HEAP_BOUNDS_TOLD.load(Relaxed);
    let lo = HEAP_BOUNDS_LO.load(Relaxed);
    let hi = HEAP_BOUNDS_HI.load(Relaxed);
    std::sync::atomic::fence(Acquire);
    if HEAP_BOUNDS_SEQ.load(Relaxed) != seq1 {
        return false;
    }
    told == crate::regions::told() && (address < lo || address >= hi)
}

/// The staged view of placed record `i`, `generation` that carries no slot
/// (or one its set has no more): of per-frame memory, the binding thread's
/// own view in its set, else a kept view of placed memory; found, or with
/// `make` made now.
fn take_placed(i: u32, generation: u32, make: bool) -> Got {
    let key = u64::from(generation) << 32 | u64::from(i);
    let framed = if crate::perf_flags::bind_tls_hoist() {
        match super::placed_address(i, generation) {
            None => None,
            Some(address) if address_outside_graphics_heap_fast(address) => None,
            Some(address) => with_mine(|m| {
                m.begin();
                if !within(&m.heap, address, address + 1) {
                    return None;
                }
                let heap = heap()?;
                if let Some(f) = m.fallback.get(&key)
                    && heap.owner[f.slot as usize].load(Acquire) == m.set.serial
                    && kept_view_usable(f.store_ready)
                {
                    count(N::FallbackFound);
                    return Some(Got::Staged(Taken::framed(Arc::as_ptr(f), Found::Fallback, false)));
                }
                if !make {
                    return Some(Got::Gone);
                }
                let view = view_at(i, generation)?;
                let range = range(&view).filter(|r| within(&m.heap, r.0, r.1))?;
                if !matches!(&view, View::Placed(_, resource, _) if resource[0] == BUFFER) {
                    return None;
                }
                Some(match m.frame(heap, view, range) {
                    Ok((framed, _)) => {
                        count(N::FallbackMade);
                        let taken = Taken::framed(Arc::as_ptr(&framed), Found::Fallback, true);
                        m.fallback.insert(key, framed);
                        Got::Staged(taken)
                    }
                    Err(got) => got,
                })
            }),
        }
    } else {
        with_mine(|m| {
            m.begin();
            let address = super::placed_address(i, generation)?;
            if !within(&m.heap, address, address + 1) {
                return None;
            }
            let heap = heap()?;
            if let Some(f) = m.fallback.get(&key)
                && heap.owner[f.slot as usize].load(Acquire) == m.set.serial
                && kept_view_usable(f.store_ready)
            {
                count(N::FallbackFound);
                return Some(Got::Staged(Taken::framed(Arc::as_ptr(f), Found::Fallback, false)));
            }
            if !make {
                return Some(Got::Gone);
            }
            // Made again in another slot if a change met it (the old one stays
            // its set's until the set goes).
            let view = view_at(i, generation)?;
            let range = range(&view).filter(|r| within(&m.heap, r.0, r.1))?;
            if !matches!(&view, View::Placed(_, resource, _) if resource[0] == BUFFER) {
                return None;
            }
            Some(match m.frame(heap, view, range) {
                Ok((framed, _)) => {
                    count(N::FallbackMade);
                    let taken = Taken::framed(Arc::as_ptr(&framed), Found::Fallback, true);
                    m.fallback.insert(key, framed);
                    Got::Staged(taken)
                }
                Err(got) => got,
            })
        })
    };
    if let Some(got) = framed {
        return got;
    }
    // (A placed texture, or a view that runs past the heap: kept across
    // frames, by address.)
    let now = now();
    let mut shared = shard(key).lock().unwrap_or_else(|e| e.into_inner());
    if let Some(found) = shared.get(&key) {
        // (A change that met its range said so on it, [`changed`].)
        if !found.met.load(Acquire) && kept_view_usable(found.store_ready) {
            touch(&found.used, now);
            return Got::Staged(Taken::kept(found, Found::Fallback, false));
        }
        // One no change met (this stage stores to its buffer) stays until
        // another takes its place: a list that names it is told of a change
        // by the one in the index.
        if !make && !found.met.load(Acquire) {
            return Got::Gone;
        }
        // Out of its map and its index, it ends. No change finds it from
        // here on, so it answers no kept handle either ([`PlacedHandle`]):
        // said once it is out of the index, as a change that finds it there
        // said to be met counts nothing.
        let stale = shared.remove(&key);
        let ranged = unranged(key);
        if let Some(stale) = stale {
            // Counted too: a list that names its slot would hear of no change
            // of its memory any more, neither of one told before the stamp of
            // the view made below nor, if none is made (no staging slot,
            // refused), of any later one, this stage's own among them.
            if !stale.met.swap(true, AcqRel) {
                moved_now();
            }
            retire(Ended::Kept(stale));
        }
        drop(ranged);
        count(N::Stale);
    }
    if !make {
        return Got::Gone;
    }
    let Some(view) = view_at(i, generation) else {
        count(N::Gone);
        return Got::Gone;
    };
    match make_kept(view, key) {
        Ok(kept) => {
            if let Some((start, end)) = kept.range {
                let mut ranged = RANGED_PLACED.lock().unwrap_or_else(|e| e.into_inner());
                // A change told while it was made (after the stamp) that
                // meets it: this bind uses it, no other finds it, and it
                // ends now, counted as moved ([`MOVED`]: the list that takes
                // its word is taken again at its next bind). (A change told
                // after this look finds it in `ranged` and says so on it.)
                if SEQ.load(SeqCst) != kept.stamp && met_since(kept.stamp, (start, end)) {
                    moved_now();
                    count(N::MetWhileMade);
                    retire(Ended::Kept(kept.clone()));
                    return Got::Staged(Taken::kept(&kept, Found::Fallback, true));
                }
                // (One left in the index under the record's words is in no
                // map: no look finds it.)
                let was = ranged.get_or_insert_with(Ranged::default).insert(key, kept.clone(), start, end);
                drop(ranged);
                if let Some(was) = was {
                    retire(Ended::Kept(was));
                }
            }
            kept.used.store(now, Relaxed);
            // (None is there: the map was found without one, under its lock.)
            if let Some(was) = shared.insert(key, kept.clone()) {
                retire(Ended::Kept(was));
            }
            Got::Staged(Taken::kept(&kept, Found::Fallback, true))
        }
        Err(got) => got,
    }
}

/// Makes `view`'s host view in a staging slot, as a kept view of record
/// words `key`; what the list's entry is instead if it cannot.
fn make_kept(view: View, key: u64) -> Result<Arc<Kept>, Got> {
    let Some(heap) = heap() else {
        count(N::Direct);
        return Err(Got::Direct(view));
    };
    let Some(slot) = with_mine(|m| m.slot(heap)) else {
        count(N::Direct);
        return Err(Got::Direct(view));
    };
    let at = cpu(heap, slot);
    // Before the making: a change it does not see comes after.
    let stamp = SEQ.load(SeqCst);
    let null = of_nothing(&view);
    #[cfg(feature = "diagnostics")]
    {
        crate::nullviews::clear();
        crate::nullviews::path(crate::nullviews::PATH_LIST);
    }
    // With the bytes its raw view begins early by, for the slot's entry in
    // the heap's table of shifts.
    let (made_view, prefound) = if crate::perf_flags::desc_make_fast() {
        super::host::make_with_buffer_for_stage(&view, at)
    } else {
        (super::host::make(&view, at), None)
    };
    let resource = match made_view {
        Some((resource, shift)) => {
            let stride_word = super::host::view_stride_word(&view);
            let shift = super::host::shift_for_stride(shift, stride_word);
            super::host::write_shift(heap.shifts.as_deref(), heap.base + slot, shift);
            super::host::write_stride(heap.strides.as_deref(), heap.base + slot, stride_word);
            #[cfg(feature = "diagnostics")]
            if let Some(resource) = &resource {
                crate::host::shown_after_let_go(resource, heap.base + slot, "a staged view");
            }
            resource
        }
        // The title's own null view: the host's null view of its kind,
        // staged like any other.
        None if null => {
            super::host::null_for(&view, at);
            super::host::write_shift(heap.shifts.as_deref(), heap.base + slot, 0);
            super::host::write_stride(heap.strides.as_deref(), heap.base + slot, 0);
            None
        }
        None => {
            with_mine(|m| m.slots.push(slot));
            count(N::Refused + refused_kind(&view));
            return Err(Got::Refused(view));
        }
    };
    let range = range(&view);
    let placed = matches!(view, View::Placed(..));
    let buffer = range.is_some() && !matches!(&view, View::Placed(false, resource, _) if resource[0] != BUFFER);
    if null {
        count(N::Nulls);
    } else {
        count(N::Made + usize::from(placed) * 2 + usize::from(!buffer));
    }
    #[cfg(feature = "diagnostics")]
    if let Some(range) = range
        && placed
        && buffer
        && !null
    {
        let class = with_mine(|m| memory_class(&m.heap, range));
        count(N::PlacedClass + class);
    }
    // The bind path's finds (`drawstat::FINDS`): a buffer view's making
    // finds its copy, and resolving it below again.
    #[cfg(feature = "diagnostics")]
    if buffer {
        use super::host::drawstat;
        drawstat::add(drawstat::FINDS + drawstat::FIND_KINDS - 1, 1);
    }
    // The copy the view reads, as `readable` would resolve it now (after
    // `stamp`: a change it does not see comes after), if the memory it was
    // found by lies in `range`, whose changes make the view again (not so
    // for a view that begins past its buffer's end, found by its own
    // range).
    let resolved = match range {
        Some((start, end)) if buffer => {
            let found = if crate::perf_flags::desc_make_fast() {
                super::host::buffer_copy_by_with(&view, prefound)
            } else {
                super::host::buffer_copy_by(&view)
            };
            found
                .filter(|(_, (at, len))| *at >= start && at.saturating_add((*len).max(1)) <= end)
                .map(|((copy, at, len), _)| (copy.shared(), at, len))
        }
        _ => None,
    };
    // Of a texture view, what a use of it finds it to be, as `readable`
    // would find it now (after `stamp`, and after its host view made its
    // host copy): kept if it holds no host resource but the one the view's
    // own holds.
    let shows = resource.as_ref().map(windows::core::Interface::as_raw);
    let texture = if buffer || null { None } else { super::host::texture_use(&view) };
    let texture = texture.filter(|t| {
        t.side.twin.is_none()
            && t.side.copy.as_ref().is_none_or(|c| Some(windows::core::Interface::as_raw(&c.texture)) == shows)
    });
    let store_ready = !buffer || store_ready_for_view(&view, &resource, resolved.as_ref());
    let staged = Staged {
        slot,
        index: heap.base + slot,
        resource,
        #[cfg(feature = "diagnostics")]
        why: crate::nullviews::last(),
    };
    let is_nothing = of_nothing(&view);
    let is_texture = super::host::is_texture_view(&view);
    let is_buffer_only = !is_nothing
        && resolved.is_some()
        && texture.is_none()
        && (matches!(&view, View::Placed(_, r, _) if r[0] == BUFFER) || !is_texture);
    let is_noop_texture = !is_nothing && is_texture && noop_texture(texture.as_ref(), range);
    Ok(Arc::new(Kept {
        key,
        staged,
        resolved,
        is_nothing,
        is_buffer_only,
        is_texture,
        is_noop_texture,
        store_ready,
        texture,
        range,
        stamp,
        met: AtomicBool::new(false),
        used: AtomicU64::new(0),
        view,
    }))
}

/// Whether a use of a texture view has nothing to do for as long as the view
/// answers ([`Kept::is_noop_texture`]): it found no host side, and what could
/// give it one is told at the address the view is kept by (`range`: a texture
/// object or a texture the host writes comes to lie there, `crate::resource`
/// `object_changed`; the registry's entry there changes, `crate::texevents`
/// `told`), which ends the view. A view by its texture object (no `range`) has
/// a host side; one found without is asked at every use as before.
fn noop_texture(texture: Option<&super::host::TextureUse>, range: Option<(u64, u64)>) -> bool {
    range.is_some()
        && texture.is_some_and(|t| {
            t.placed.is_none() && t.side.copy.is_none() && t.side.alias.is_none() && t.side.twin.is_none()
        })
}

/// At the title's making of `view`, a placed view whose record words are
/// `i`, `generation`: a view of per-frame memory (a placed buffer view
/// whose memory lies in the graphics heap) is made now, by the calling
/// thread, in a slot of its set, unless it reads bytes of the fed heap,
/// of which none is made ([`bytes_words`]); the words its record carries
/// for either ([`super::Record::carried`]). A
/// shader view of a placed texture or of a mip handle, and a view of a
/// piece of a streamed buffer (`crate::pieces`), is given its entry of
/// [`PLACED_TABLE`], and its record carries that ([`named`]; its host view
/// is made at its first use). Zero words for any other view, or one not
/// made (no staging region yet, no slot free, refused).
#[inline]
pub(crate) fn bytes_words_for(i: u32, generation: u32, at: u64, len: u32) -> [u32; 5] {
    ways::add(Way::Bytes);
    bytes_words(&Record { i, generation, carried: [0; 5] }, at, len)
}

pub(crate) fn carry(view: &View, i: u32, generation: u32) -> [u32; 5] {
    let View::Placed(unordered, resource, desc) = view else { return [0; 5] };
    let entry = |place: u64| {
        let r = Record { i, generation, carried: [0; 5] };
        match named(u64::from(generation) << 32 | u64::from(i), place) {
            Some((entry, at)) => entry_words(&r, entry, at),
            None => [0; 5],
        }
    };
    if resource[0] != BUFFER {
        let kind = generation >> KIND_SHIFT;
        return match range(view).filter(|_| !*unordered && (kind == PLACED || kind == MIP)) {
            Some((place, _)) => entry(place),
            None => [0; 5],
        };
    }
    if generation >> KIND_SHIFT != PLACED {
        return [0; 5];
    }
    let Some(range) = range(view) else { return [0; 5] };
    // A view of a piece: the piece's release ends it (`crate::pieces`).
    if crate::pieces::holds(range.0, 1) {
        count(N::NamedPieces);
        return entry(range.0);
    }
    // A view of bytes of the fed heap: the record carries where they lie,
    // and no view of them is made here.
    let way = if *unordered {
        Way::Unordered
    } else {
        match super::host::fed_bytes(resource, desc) {
            Ok((at, len)) => {
                ways::add(Way::Bytes);
                return bytes_words(&Record { i, generation, carried: [0; 5] }, at, len);
            }
            Err(super::host::NotFed::Typed) => Way::Typed,
            Err(super::host::NotFed::Outside) => Way::Outside,
        }
    };
    ways::add(way);
    let Some(heap) = heap() else { return [0; 5] };
    with_mine(|m| {
        m.begin();
        if !within(&m.heap, range.0, range.1) {
            return [0; 5];
        }
        let Ok((framed, position)) = m.frame(heap, view.clone(), range) else {
            return [0; 5];
        };
        count(N::Carried);
        #[cfg(feature = "diagnostics")]
        count(N::CarriedClass + memory_class(&m.heap, range));
        let r = Record { i, generation, carried: [0; 5] };
        carried_words(
            &r,
            &Carried { index: framed.index, slot: framed.slot, serial: m.set.serial, position },
        )
    })
}

/// A thread's own: the staging slots it took and has not used, its set of
/// views of per-frame memory, and the views it made at a bind in that set.
struct Mine {
    slots: Vec<u32>,
    set: Arc<FrameSet>,
    /// The frame it began `set` in.
    framed_in: u64,
    /// The views of per-frame memory it made at a bind since it began
    /// `set`, by record words.
    fallback: Map<Arc<Framed>>,
    /// The views it made in `set`.
    made: usize,
    /// The graphics heap's runs (`crate::regions::graphics_heap`), as of
    /// `heap_told` reservations told.
    heap: Vec<(u64, u64)>,
    heap_told: u64,
}

impl Drop for Mine {
    fn drop(&mut self) {
        // Only unused slots return immediately. The set's
        // own Drop retires its views after this free-list guard is gone.
        if !self.slots.is_empty() && let Some(heap) = heap() {
            heap.free.lock().unwrap_or_else(|e| e.into_inner()).append(&mut self.slots);
        }
    }
}

static MINES: Mutex<Vec<Weak<Mutex<Mine>>>> = Mutex::new(Vec::new());

thread_local! {
    static MINE: Arc<Mutex<Mine>> = {
        let mine = Arc::new(Mutex::new(Mine {
            slots: Vec::new(),
            set: FrameSet::new(),
            framed_in: 0,
            fallback: Map::default(),
            made: 0,
            heap: Vec::new(),
            heap_told: u64::MAX,
        }));
        MINES.lock().unwrap_or_else(|e| e.into_inner()).push(Arc::downgrade(&mine));
        mine
    };
}

/// `f` with the calling thread's own locked (by that thread, and by the
/// submitting thread's sweep, which only tries).
fn with_mine<R>(f: impl FnOnce(&mut Mine) -> R) -> R {
    MINE.with(|m| f(&mut m.lock().unwrap_or_else(|e| e.into_inner())))
}

impl Mine {
    /// Before a view of per-frame memory is made or looked for: another set
    /// at a new frame, and the graphics heap's runs as told.
    fn begin(&mut self) {
        let frame = crate::frame::current();
        if frame != self.framed_in || self.made >= FRAMED_MOST {
            self.next_set(frame);
        }
        let told = crate::regions::told();
        if told != self.heap_told {
            self.heap_told = told;
            self.heap = crate::regions::graphics_heap();
            publish_graphics_heap_bounds(told, &self.heap);
        }
    }

    /// Ends the thread's set of views of per-frame memory and begins
    /// another: the old set ends when the thread lets go of it (its slots
    /// wait for the lists that may name them, [`retire`]), and a record that
    /// carries none of the new set's is made again in it.
    fn next_set(&mut self, frame: u64) {
        self.framed_in = frame;
        if self.made == 0 {
            return;
        }
        self.made = 0;
        self.fallback.clear();
        self.set = FrameSet::new();
        count(N::Sets);
    }

    /// Makes `view`, a placed buffer view of per-frame memory `range`, in a
    /// slot of the thread's set: it and its place in the set; what the
    /// list's entry is instead if it cannot.
    fn frame(&mut self, heap: &Heap, view: View, range: (u64, u64)) -> Result<(Arc<Framed>, u32), Got> {
        let Some(slot) = self.slot(heap) else {
            count(N::Direct);
            return Err(Got::Direct(view));
        };
        // Before the making: a change it does not see comes after.
        let stamp = SEQ.load(SeqCst);
        #[cfg(feature = "diagnostics")]
        {
            crate::nullviews::clear();
            crate::nullviews::path(crate::nullviews::PATH_LIST);
        }
        let (made_view, prefound) = if crate::perf_flags::desc_make_fast() {
            super::host::make_with_buffer_for_stage(&view, cpu(heap, slot))
        } else {
            (super::host::make(&view, cpu(heap, slot)), None)
        };
        let Some((resource, shift)) = made_view else {
            self.slots.push(slot);
            count(N::Refused + refused_kind(&view));
            return Err(Got::Refused(view));
        };
        let stride_word = super::host::view_stride_word(&view);
        let shift = super::host::shift_for_stride(shift, stride_word);
        super::host::write_shift(heap.shifts.as_deref(), heap.base + slot, shift);
        super::host::write_stride(heap.strides.as_deref(), heap.base + slot, stride_word);
        #[cfg(feature = "diagnostics")]
        if let Some(resource) = &resource {
            crate::host::shown_after_let_go(resource, heap.base + slot, "a staged view");
        }
        #[cfg(feature = "diagnostics")]
        {
            use super::host::drawstat;
            drawstat::add(drawstat::FINDS + drawstat::FIND_KINDS - 1, 1);
        }
        // As for a kept view ([`make_kept`]).
        let resolved = (if crate::perf_flags::desc_make_fast() {
            super::host::buffer_copy_by_with(&view, prefound)
        } else {
            super::host::buffer_copy_by(&view)
        })
        .filter(|(_, (at, len))| *at >= range.0 && at.saturating_add((*len).max(1)) <= range.1)
        .map(|((copy, at, len), _)| (copy.shared(), at, len));
        let store_ready = store_ready_for_view(&view, &resource, resolved.as_ref());
        let framed = Framed {
            view,
            slot,
            index: heap.base + slot,
            range,
            stamp,
            resolved,
            store_ready,
            #[cfg(feature = "diagnostics")]
            why: crate::nullviews::last(),
        };
        let (framed, position) = self.set.add(heap, framed, resource);
        self.made += 1;
        // A change told while it was made that meets it: its slot is not
        // its set's. (A change told after this look finds it in its set.)
        if SEQ.load(SeqCst) != stamp && met_since(stamp, range) {
            if heap.owner[slot as usize].compare_exchange(self.set.serial, 0, AcqRel, Relaxed).is_ok() {
                moved_now();
            }
            count(N::MetWhileMade);
        }
        Ok((framed, position))
    }

    /// A staging slot: one of the thread's, or of a block newly taken.
    fn slot(&mut self, heap: &Heap) -> Option<u32> {
        if let Some(slot) = self.slots.pop() {
            return Some(slot);
        }
        {
            let mut free = heap.free.lock().unwrap_or_else(|e| e.into_inner());
            let n = free.len().min(BLOCK as usize);
            let at = free.len() - n;
            self.slots.extend(free.drain(at..));
        }
        if self.slots.is_empty() {
            let first = heap.next.fetch_add(BLOCK, Relaxed);
            if first.checked_add(BLOCK).is_none_or(|end| end > heap.slots) {
                heap.next.fetch_sub(BLOCK, Relaxed);
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| {
                    tracing::warn!(
                        slots = heap.slots,
                        "staged views: the staged region is full; views are made at single slots of their lists"
                    )
                });
                return None;
            }
            self.slots.extend(first..first + BLOCK);
        }
        self.slots.pop()
    }
}

/// Clears entry `e`'s published key if it still answers `generation`.
fn clear_released_key(e: &Entry, generation: u32) {
    let key = e.key.load(Acquire);
    if answers(key, generation) && e.key.compare_exchange(key, 0, AcqRel, Relaxed).is_ok() {
        moved_now();
        count(N::Cleared);
    }
}

/// The title released a resource whose views were table entries
/// (`super::forget`): entry `i`'s view of `generation` answers no more.
/// Called with the view table locked; returns whether entry `i`'s page
/// exists so the caller can retire any kept view after dropping `VIEWS`.
pub(crate) fn forgot(i: u32, generation: u32) -> bool {
    count(N::Releases);
    let Some(e) = entry_made(i) else {
        return false;
    };
    clear_released_key(e, generation);
    true
}

/// Retires table entry `i`'s kept view for `generation` after `VIEWS` has
/// been dropped. Rechecks `held`'s generation under `e.kept` so a reused
/// slot of a newer generation is preserved, and clears any key published
/// between `VIEWS` unlock and `e.kept` acquisition before clearing `e.view`.
fn forgot_in(
    table: &Table,
    ranged: &Mutex<Option<Ranged<u32, u32>>>,
    i: u32,
    generation: u32,
) -> Option<Ended> {
    let e = table.made(i)?;
    let mut held = e.kept.lock().unwrap_or_else(|e| e.into_inner());
    if (held.as_ref()?.key >> 32) as u32 != generation {
        return None;
    }
    clear_released_key(e, generation);
    e.used.store(0, Relaxed);
    // Its key cleared, then its place: it answers no more, and ends.
    e.view.store(std::ptr::null_mut(), Release);
    let kept = held.take()?;
    if kept.range.is_some()
        && let Some(ranged) = ranged.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
    {
        ranged.remove(i);
    }
    Some(Ended::Kept(kept))
}

/// Retires any kept views for `(entry, generation)` pairs collected while
/// `VIEWS` was held, batching them through [`retire_all`] once `VIEWS` has
/// been dropped.
pub(crate) fn retire_released(entries: &[(u32, u32)]) {
    if entries.is_empty() {
        return;
    }
    let retired: Vec<Ended> = entries
        .iter()
        .filter_map(|&(i, generation)| forgot_in(&TABLE, &RANGED, i, generation))
        .collect();
    if !retired.is_empty() {
        retire_all(retired);
    }
}

/// Whether `view` is one the title made of no resource: a null view of its
/// own. It keeps one for each kind of view a shader declares (shader and
/// unordered views of 1D, 2D, cube or 2D array, and 3D textures and of
/// buffers), and its tables show them where a pass binds nothing.
pub(crate) fn of_nothing(view: &View) -> bool {
    matches!(view, View::Shader(0, _) | View::Unordered(0, ..))
}

/// What a view whose making was refused views, for the report: a shader
/// view of a texture (0) or of a buffer (1), an unordered view of a texture
/// (2) or of a buffer (3), a placed buffer view (4), a placed texture view
/// (5).
fn refused_kind(view: &View) -> usize {
    let buffer = |r: &usize| usize::from(crate::resource::buffer_bytes(*r as This).is_some());
    match view {
        View::Shader(r, _) => buffer(r),
        View::Unordered(r, ..) => 2 + buffer(r),
        View::Placed(_, resource, _) if resource[0] == BUFFER => 4,
        _ => 5,
    }
}

/// The addresses whose changes ([`changed`]) `view` is made again for: the
/// title memory a buffer view's host copy is found by; the address of a
/// placed texture (for the title's texture events, and for
/// `crate::formatviews`: a view in another format there is a view of the
/// texture the host writes there, while one does); none for another view
/// of a texture.
fn range(view: &View) -> Option<(u64, u64)> {
    match view {
        View::Placed(false, resource, desc) if resource[0] != BUFFER => {
            let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            Some((address, address.saturating_add(1)))
        }
        View::Placed(_, resource, desc) if resource[0] == BUFFER => {
            let len = u64::from(resource[4]) | u64::from(resource[5]) << 32;
            let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            Some((address, address.saturating_add(len.max(1))))
        }
        View::Shader(r, _) | View::Unordered(r, _, _) => {
            let (data, len) = crate::resource::buffer_bytes(*r as This)?;
            Some((data as u64, (data as u64).saturating_add(len.max(1))))
        }
        _ => None,
    }
}

/// Parses `XIAOHU_INCREMENTAL_STAGE_SWEEP`: OFF by default, ON for `1`, `on`,
/// `true`, or `yes`.
fn parse_incremental_stage_sweep(raw: Option<&str>) -> bool {
    match raw.map(str::trim) {
        Some(v)
            if v == "1"
                || v.eq_ignore_ascii_case("on")
                || v.eq_ignore_ascii_case("true")
                || v.eq_ignore_ascii_case("yes") =>
        {
            true
        }
        _ => false,
    }
}

/// Whether bounded incremental descriptor stage sweep outside the submit lock
/// is enabled (`XIAOHU_INCREMENTAL_STAGE_SWEEP=1`, default OFF).
pub(crate) fn incremental_stage_sweep() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("XIAOHU_INCREMENTAL_STAGE_SWEEP")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("VICTORY_INCREMENTAL_STAGE_SWEEP")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            });
        let on = parse_incremental_stage_sweep(raw.as_deref());
        if on {
            tracing::info!(
                "staged views: incremental stage sweep outside submit lock enabled (XIAOHU_INCREMENTAL_STAGE_SWEEP=1)"
            );
        }
        on
    })
}

/// Sweeps up to `ceil(allocated / 4)` allocated pages of `table` starting at
/// `*cursor` (wrapping around `0..PAGES`), collecting expired `Ended::Kept`
/// entries into `retired` outside `e.kept` locks while synchronizing
/// `ranged.remove()` under `e.kept` only when `kept.range.is_some()`.
fn sweep_table_incremental(
    table: &Table,
    ranged: &Mutex<Option<Ranged<u32, u32>>>,
    let_go: N,
    cursor: &AtomicUsize,
    now: u64,
    retired: &mut Vec<Ended>,
) -> usize {
    let alloc_count = table.0.iter().filter(|p| p.get().is_some()).count();
    if alloc_count == 0 {
        return 0;
    }
    let budget = alloc_count.div_ceil(4);
    let start = cursor.load(Relaxed) % PAGES;
    let mut swept = 0usize;
    let mut next_cursor = start;
    for offset in 0..PAGES {
        let p = (start + offset) % PAGES;
        next_cursor = (p + 1) % PAGES;
        let Some(page) = table.0[p].get() else { continue };
        for (n, e) in page.iter().enumerate() {
            let used = e.used.load(Relaxed);
            if used == 0 {
                continue;
            }
            let key = e.key.load(Acquire);
            if key != 0 && (used + IDLE_FRAMES >= now || e.key.compare_exchange(key, 0, AcqRel, Relaxed).is_err()) {
                continue;
            }
            if key != 0 {
                moved_now();
            }
            // (Busy: a making; looked at again next time.)
            let Ok(mut held) = e.kept.try_lock() else { continue };
            if e.key.load(Acquire) != 0 {
                continue;
            }
            e.used.store(0, Relaxed);
            // Its key cleared, then its place: it answers no more, and
            // ends.
            e.view.store(std::ptr::null_mut(), Release);
            if let Some(kept) = held.take() {
                count(let_go);
                if kept.range.is_some()
                    && let Some(ranged) = ranged.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
                {
                    ranged.remove((p * PAGE + n) as u32);
                }
                retired.push(Ended::Kept(kept));
            }
        }
        swept += 1;
        if swept >= budget {
            break;
        }
    }
    cursor.store(next_cursor, Relaxed);
    swept
}

/// Every [`SWEEP_FRAMES`] frames: lets go of the kept views no list used
/// for [`IDLE_FRAMES`] frames and of those that answer no more, and ends
/// the sets of threads that make views no more. Called before a submission
/// starts, by the thread that submits.
pub(crate) fn sweep() {
    sweep_at(crate::frame::current());
}

fn sweep_at(frame: u64) {
    static SWEPT: AtomicU64 = AtomicU64::new(0);
    static TABLE_CURSOR: AtomicUsize = AtomicUsize::new(0);
    static PLACED_CURSOR: AtomicUsize = AtomicUsize::new(0);
    let last = SWEPT.load(Relaxed);
    if frame < last + SWEEP_FRAMES || SWEPT.compare_exchange(last, frame, Relaxed, Relaxed).is_err() {
        return;
    }
    let now = frame + 1;
    if incremental_stage_sweep() {
        let mut retired: Vec<Ended> = Vec::new();
        for (table, ranged, let_go, cursor) in [
            (&TABLE, &RANGED, N::LetGo, &TABLE_CURSOR),
            (&PLACED_TABLE, &RANGED_ENTRIES, N::LetGoPlaced, &PLACED_CURSOR),
        ] {
            sweep_table_incremental(table, ranged, let_go, cursor, now, &mut retired);
        }
        let began = oldest_began();
        for shared in &SHARED {
            // (Retired and let go after the locks, batched with table sweeps.)
            let mut gone: Vec<Arc<Kept>> = Vec::new();
            let mut unindexed: Vec<Arc<Kept>> = Vec::new();
            {
                let mut bucket = shared.0.lock().unwrap_or_else(|e| e.into_inner());
                bucket.drain_idle(now, began, &mut gone);
                if gone.iter().any(|view| view.range.is_some())
                    && let Some(ranged) = RANGED_PLACED.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
                {
                    unindexed.extend(
                        gone.iter()
                            .filter(|view| view.range.is_some())
                            .filter_map(|view| ranged.remove(view.key)),
                    );
                }
                count_n(N::LetGoPlaced, gone.len() as u64);
            }
            // Out of their map and its index, move into `retired` before dropping `unindexed`
            // so the last `Arc` ref stays alive until the batched `retire_all` below.
            retired.extend(gone.into_iter().map(Ended::Kept));
            drop(unindexed);
        }
        if !retired.is_empty() {
            retire_all(retired);
        }
    } else {
        for (table, ranged, let_go) in [(&TABLE, &RANGED, N::LetGo), (&PLACED_TABLE, &RANGED_ENTRIES, N::LetGoPlaced)] {
            for (p, page) in table.0.iter().enumerate() {
                let Some(page) = page.get() else { continue };
                for (n, e) in page.iter().enumerate() {
                    let used = e.used.load(Relaxed);
                    if used == 0 {
                        continue;
                    }
                    let key = e.key.load(Acquire);
                    if key != 0 && (used + IDLE_FRAMES >= now || e.key.compare_exchange(key, 0, AcqRel, Relaxed).is_err()) {
                        continue;
                    }
                    if key != 0 {
                        moved_now();
                    }
                    // (Busy: a making; looked at again next time.)
                    let Ok(mut held) = e.kept.try_lock() else { continue };
                    if e.key.load(Acquire) != 0 {
                        continue;
                    }
                    e.used.store(0, Relaxed);
                    // Its key cleared, then its place: it answers no more, and
                    // ends.
                    e.view.store(std::ptr::null_mut(), Release);
                    if let Some(kept) = held.take() {
                        count(let_go);
                        retire(Ended::Kept(kept));
                    }
                    // Under the entry's lock: a making of it inserts its range so.
                    if let Some(ranged) = ranged.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                        ranged.remove((p * PAGE + n) as u32);
                    }
                }
            }
        }
        let began = oldest_began();
        for shared in &SHARED {
            // (Retired and let go after the locks.)
            let mut gone: Vec<Arc<Kept>> = Vec::new();
            let mut unindexed: Vec<Arc<Kept>> = Vec::new();
            {
                let mut bucket = shared.0.lock().unwrap_or_else(|e| e.into_inner());
                bucket.drain_idle(now, began, &mut gone);
                if gone.iter().any(|view| view.range.is_some())
                    && let Some(ranged) = RANGED_PLACED.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
                {
                    unindexed.extend(
                        gone.iter()
                            .filter(|view| view.range.is_some())
                            .filter_map(|view| ranged.remove(view.key)),
                    );
                }
                count_n(N::LetGoPlaced, gone.len() as u64);
            }
            // Out of their map and its index, they end.
            retire_all(gone.into_iter().map(Ended::Kept));
            drop(unindexed);
        }
    }
    // Threads that make views of per-frame memory no more: their sets end.
    // Release the registry before locking a mine or dropping its last strong
    // reference: a worker can exit while the sweep holds that reference.
    let mines = {
        let mut registry = MINES.lock().unwrap_or_else(|e| e.into_inner());
        let mut live = Vec::with_capacity(registry.len());
        registry.retain(|entry| {
            if let Some(mine) = entry.upgrade() {
                live.push(mine);
                true
            } else {
                false
            }
        });
        live
    };
    for mine in mines {
        let Ok(mut mine) = mine.try_lock() else { continue };
        if frame >= mine.framed_in + 4 * SWEEP_FRAMES {
            mine.next_set(frame);
        }
    }
}

/// Hard cap on consecutive submits a budgeted sweep pass may carry across
/// before finishing the remainder regardless of `XIAOHU_SUBMIT_SWEEP_BUDGET`.
pub(crate) const SWEEP_HARD_CAP_SUBMITS: u32 = 8;
/// Hard cap on frame lag between the start of a budgeted sweep pass and the
/// current frame before finishing regardless of `XIAOHU_SUBMIT_SWEEP_BUDGET`.
pub(crate) const SWEEP_HARD_CAP_FRAMES: u64 = 8;
/// Hard cap on carried work units: when more than this many units remain in
/// the active pass as the budget expires, the slice keeps sweeping down to the
/// cap (counted as a hard-cap finish/clamp).
pub(crate) const SWEEP_HARD_CAP_BACKLOG: usize = 512;

/// Outcome of one budgeted sweep slice.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct BudgetSliceResult {
    /// Units processed during this slice.
    processed: usize,
    /// Remaining units carried to the next submit (`0` = pass finished).
    remaining: usize,
    /// Whether this slice stopped early due to the microsecond budget.
    cut_short: bool,
    /// Whether the hard cap forced extra work past the microsecond budget.
    hard_cap_hit: bool,
}

/// Stateful resumable sweep queue for `XIAOHU_SUBMIT_SWEEP_BUDGET`.
/// Generic over the work unit `W` so unit tests exercise the exact carry-over,
/// hard-cap, and no-loss logic without a live D3D12 device.
struct BudgetedSweepQueue<W> {
    units: Vec<W>,
    cursor: usize,
    pass_frame: u64,
    pass_now: u64,
    carried_submits: u32,
}

impl<W> BudgetedSweepQueue<W> {
    const fn new() -> Self {
        Self {
            units: Vec::new(),
            cursor: 0,
            pass_frame: 0,
            pass_now: 0,
            carried_submits: 0,
        }
    }

    #[inline]
    fn remaining(&self) -> usize {
        self.units.len().saturating_sub(self.cursor)
    }

    #[inline]
    fn is_active(&self) -> bool {
        self.cursor < self.units.len()
    }

    fn start_pass(&mut self, frame: u64, units: Vec<W>) {
        debug_assert!(!self.is_active(), "cannot start a new pass while items remain");
        self.units = units;
        self.cursor = 0;
        self.pass_frame = frame;
        self.pass_now = frame + 1;
        self.carried_submits = 0;
    }

    /// Runs units from the current pass while `elapsed_us() < budget_us`,
    /// always executing at least one unit for forward progress. When the budget
    /// expires, enforces the hard caps (`max_carries`, `max_frames`,
    /// `max_backlog`) so the carried backlog can never grow without bound.
    fn step(
        &mut self,
        current_frame: u64,
        budget_us: u64,
        max_carries: u32,
        max_frames: u64,
        max_backlog: usize,
        mut elapsed_us: impl FnMut() -> u64,
        mut run_unit: impl FnMut(&W, u64, u64),
    ) -> BudgetSliceResult {
        let mut res = BudgetSliceResult::default();
        if !self.is_active() {
            return res;
        }
        let pass_frame = self.pass_frame;
        let pass_now = self.pass_now;
        let mut force_finish = false;

        while self.cursor < self.units.len() {
            let unit = &self.units[self.cursor];
            run_unit(unit, pass_frame, pass_now);
            self.cursor += 1;
            res.processed += 1;

            let rem = self.remaining();
            if rem == 0 {
                break;
            }
            if force_finish {
                continue;
            }
            if elapsed_us() >= budget_us {
                let next_carries = self.carried_submits.saturating_add(1);
                let age_frames = current_frame.saturating_sub(pass_frame);
                if next_carries >= max_carries || age_frames >= max_frames {
                    // Hard cap on carry duration/submits: finish the pass now.
                    force_finish = true;
                    res.hard_cap_hit = true;
                    continue;
                }
                if rem > max_backlog {
                    // Hard cap on backlog size: keep sweeping down to max_backlog.
                    res.hard_cap_hit = true;
                    continue;
                }
                self.carried_submits = next_carries;
                res.remaining = rem;
                res.cut_short = true;
                return res;
            }
        }

        // Pass finished cleanly (or force-finished by hard cap).
        self.units.clear();
        self.cursor = 0;
        self.carried_submits = 0;
        res.remaining = 0;
        res
    }
}

enum SweepUnit {
    TablePage(usize),
    PlacedTablePage(usize),
    SharedShard(usize),
    Mine(Arc<Mutex<Mine>>),
}

static BUDGET_SWEEP_STATE: Mutex<BudgetedSweepQueue<SweepUnit>> =
    Mutex::new(BudgetedSweepQueue::new());
static BUDGET_SWEEP_LAST_FRAME: AtomicU64 = AtomicU64::new(0);
static BUDGET_SWEEP_ACTIVE: AtomicBool = AtomicBool::new(false);
static BUDGET_SWEEP_PASS_FRAME: AtomicU64 = AtomicU64::new(0);

/// Counters for `XIAOHU_SWEEP_BUDGET` / `XIAOHU_SUBMIT_SWEEP_BUDGET` reported
/// in the 5-second status block:
/// `[0]` sweeps cut short, `[1]` items carried, `[2]` largest backlog (all-time),
/// `[3]` hard-cap finishes/clamps, `[4]` largest backlog in current 5s window,
/// `[5]` sweep slices run, `[6]` total sweep time (us), `[7]` max slice (us, all-time),
/// `[8]` max slice (us, current 5s window), `[9]` frame-budget defers to next frame.
static SWEEP_BUDGET_COUNTERS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
const SBC_CUT_SHORT: usize = 0;
const SBC_ITEMS_CARRIED: usize = 1;
const SBC_LARGEST_BACKLOG: usize = 2;
const SBC_HARD_CAP: usize = 3;
const SBC_WINDOW_MAX_BACKLOG: usize = 4;
const SBC_SLICES: usize = 5;
const SBC_TOTAL_US: usize = 6;
const SBC_MAX_SLICE_US: usize = 7;
const SBC_WINDOW_MAX_SLICE_US: usize = 8;
const SBC_FRAME_DEFERS: usize = 9;

/// Records carry-over / hard-cap counters for budgeted submit sweep slices
/// (called by both `stage::sweep_budgeted` and `Host::sweep`'s 1 Hz steps).
pub(crate) fn record_sweep_budget_slice(cut_short: bool, remaining: usize, hard_cap_hit: bool) {
    if cut_short {
        SWEEP_BUDGET_COUNTERS[SBC_CUT_SHORT].fetch_add(1, Relaxed);
        let rem = remaining as u64;
        SWEEP_BUDGET_COUNTERS[SBC_ITEMS_CARRIED].fetch_add(rem, Relaxed);
        SWEEP_BUDGET_COUNTERS[SBC_LARGEST_BACKLOG].fetch_max(rem, Relaxed);
        SWEEP_BUDGET_COUNTERS[SBC_WINDOW_MAX_BACKLOG].fetch_max(rem, Relaxed);
    }
    if hard_cap_hit {
        SWEEP_BUDGET_COUNTERS[SBC_HARD_CAP].fetch_add(1, Relaxed);
    }
}

/// Records slice count and wall time (microseconds) spent in a budgeted
/// `Host::sweep` slice.
pub(crate) fn record_sweep_budget_timing(elapsed_us: u64) {
    SWEEP_BUDGET_COUNTERS[SBC_SLICES].fetch_add(1, Relaxed);
    SWEEP_BUDGET_COUNTERS[SBC_TOTAL_US].fetch_add(elapsed_us, Relaxed);
    SWEEP_BUDGET_COUNTERS[SBC_MAX_SLICE_US].fetch_max(elapsed_us, Relaxed);
    SWEEP_BUDGET_COUNTERS[SBC_WINDOW_MAX_SLICE_US].fetch_max(elapsed_us, Relaxed);
}

/// Records that a sweep call was deferred to the next frame because the
/// current frame's `XIAOHU_SWEEP_BUDGET` was already exhausted.
pub(crate) fn record_sweep_budget_frame_defer() {
    SWEEP_BUDGET_COUNTERS[SBC_FRAME_DEFERS].fetch_add(1, Relaxed);
}

/// Whether `stage::sweep_budgeted` still has carried items waiting for the
/// next submit/frame.
#[inline]
pub(crate) fn has_sweep_backlog() -> bool {
    BUDGET_SWEEP_ACTIVE.load(Relaxed)
}

/// Frame age of an active carried `stage::sweep_budgeted` pass (`0` if idle).
#[inline]
pub(crate) fn sweep_backlog_age_frames(current_frame: u64) -> u64 {
    if !BUDGET_SWEEP_ACTIVE.load(Relaxed) {
        return 0;
    }
    current_frame.saturating_sub(BUDGET_SWEEP_PASS_FRAME.load(Relaxed))
}

/// Sweeps one allocated page of `table`, pushing expired views into `retired`
/// and removing ranged entries only when `kept.range.is_some()`.
fn sweep_one_table_page(
    table: &Table,
    ranged: &Mutex<Option<Ranged<u32, u32>>>,
    let_go: N,
    p: usize,
    now: u64,
    retired: &mut Vec<Ended>,
) {
    let Some(page) = table.0[p].get() else { return };
    for (n, e) in page.iter().enumerate() {
        let used = e.used.load(Relaxed);
        if used == 0 {
            continue;
        }
        let key = e.key.load(Acquire);
        if key != 0
            && (used + IDLE_FRAMES >= now
                || e.key.compare_exchange(key, 0, AcqRel, Relaxed).is_err())
        {
            continue;
        }
        if key != 0 {
            moved_now();
        }
        // (Busy: a making; looked at again next time.)
        let Ok(mut held) = e.kept.try_lock() else { continue };
        if e.key.load(Acquire) != 0 {
            continue;
        }
        e.used.store(0, Relaxed);
        e.view.store(std::ptr::null_mut(), Release);
        if let Some(kept) = held.take() {
            count(let_go);
            if kept.range.is_some()
                && let Some(ranged) = ranged.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
            {
                ranged.remove((p * PAGE + n) as u32);
            }
            retired.push(Ended::Kept(kept));
        }
    }
}

/// Sweeps one shard of `SHARED`, moving expired views into `retired` while
/// preserving drop order relative to `RANGED_PLACED` removals.
fn sweep_one_shared_shard(shard_idx: usize, now: u64, retired: &mut Vec<Ended>) {
    let Some(shared) = SHARED.get(shard_idx) else { return };
    let began = oldest_began();
    let mut gone: Vec<Arc<Kept>> = Vec::new();
    let mut unindexed: Vec<Arc<Kept>> = Vec::new();
    {
        let mut bucket = shared.0.lock().unwrap_or_else(|e| e.into_inner());
        bucket.drain_idle(now, began, &mut gone);
        if gone.iter().any(|view| view.range.is_some())
            && let Some(ranged) = RANGED_PLACED.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
        {
            unindexed.extend(
                gone.iter()
                    .filter(|view| view.range.is_some())
                    .filter_map(|view| ranged.remove(view.key)),
            );
        }
        count_n(N::LetGoPlaced, gone.len() as u64);
    }
    retired.extend(gone.into_iter().map(Ended::Kept));
    drop(unindexed);
}

/// Budgeted resumable staged-view sweep (`XIAOHU_SUBMIT_SWEEP_BUDGET > 0`).
/// Returns `true` if the sweep stopped early due to the microsecond budget and
/// carried remaining work to the next submit.
pub(crate) fn sweep_budgeted(start: std::time::Instant, budget_us: u64) -> bool {
    let frame = crate::frame::current();
    let mut retired: Vec<Ended> = Vec::new();
    let res = {
        let mut state = BUDGET_SWEEP_STATE.lock().unwrap_or_else(|e| e.into_inner());
        if !state.is_active() {
            let last = BUDGET_SWEEP_LAST_FRAME.load(Relaxed);
            if frame < last + SWEEP_FRAMES {
                return false;
            }
            BUDGET_SWEEP_LAST_FRAME.store(frame, Relaxed);
            let mut units = Vec::with_capacity(SHARDS + 64);
            for p in 0..PAGES {
                if TABLE.0[p].get().is_some() {
                    units.push(SweepUnit::TablePage(p));
                }
            }
            for p in 0..PAGES {
                if PLACED_TABLE.0[p].get().is_some() {
                    units.push(SweepUnit::PlacedTablePage(p));
                }
            }
            for s in 0..SHARDS {
                units.push(SweepUnit::SharedShard(s));
            }
            let mines = {
                let mut registry = MINES.lock().unwrap_or_else(|e| e.into_inner());
                let mut live = Vec::with_capacity(registry.len());
                registry.retain(|entry| {
                    if let Some(mine) = entry.upgrade() {
                        live.push(mine);
                        true
                    } else {
                        false
                    }
                });
                live
            };
            for m in mines {
                units.push(SweepUnit::Mine(m));
            }
            state.start_pass(frame, units);
        }

        let res = state.step(
            frame,
            budget_us,
            SWEEP_HARD_CAP_SUBMITS,
            SWEEP_HARD_CAP_FRAMES,
            SWEEP_HARD_CAP_BACKLOG,
            || start.elapsed().as_micros() as u64,
            |unit, pass_frame, pass_now| match unit {
                SweepUnit::TablePage(p) => {
                    sweep_one_table_page(&TABLE, &RANGED, N::LetGo, *p, pass_now, &mut retired);
                }
                SweepUnit::PlacedTablePage(p) => {
                    sweep_one_table_page(
                        &PLACED_TABLE,
                        &RANGED_ENTRIES,
                        N::LetGoPlaced,
                        *p,
                        pass_now,
                        &mut retired,
                    );
                }
                SweepUnit::SharedShard(s) => {
                    sweep_one_shared_shard(*s, pass_now, &mut retired);
                }
                SweepUnit::Mine(mine) => {
                    if let Ok(mut mine) = mine.try_lock()
                        && pass_frame >= mine.framed_in + 4 * SWEEP_FRAMES
                    {
                        mine.next_set(pass_frame);
                    }
                }
            },
        );
        BUDGET_SWEEP_PASS_FRAME.store(state.pass_frame, Relaxed);
        BUDGET_SWEEP_ACTIVE.store(state.is_active(), Relaxed);
        res
    };

    if !retired.is_empty() {
        retire_all(retired);
    }
    record_sweep_budget_slice(res.cut_short, res.remaining, res.hard_cap_hit);
    res.cut_short
}

fn format_submit_sweep_budget_line(
    budget_us: u64,
    d_cut: u64,
    d_carried: u64,
    window_max_backlog: u64,
    all_max_backlog: u64,
    d_hard_cap: u64,
    total_cut: u64,
    total_carried: u64,
    total_hard_cap: u64,
) -> String {
    format!(
        "  submit sweep budget (XIAOHU_SUBMIT_SWEEP_BUDGET={budget_us} us): +{d_cut} sweeps cut short, \
         +{d_carried} items carried, largest backlog {window_max_backlog} (peak {all_max_backlog}), \
         +{d_hard_cap} hard-cap finishes (total {total_cut} cut short, {total_carried} carried, {total_hard_cap} hard-cap)"
    )
}

#[allow(clippy::too_many_arguments)]
fn format_sweep_budget_line(
    budget_us: u64,
    d_slices: u64,
    d_cut: u64,
    d_carried: u64,
    d_defers: u64,
    window_max_backlog: u64,
    all_max_backlog: u64,
    d_hard_cap: u64,
    d_total_us: u64,
    window_max_slice_us: u64,
    all_max_slice_us: u64,
    total_slices: u64,
    total_cut: u64,
    total_carried: u64,
    total_defers: u64,
    total_hard_cap: u64,
    total_us: u64,
) -> String {
    format!(
        "  sweep budget (XIAOHU_SWEEP_BUDGET={budget_us} us): +{d_slices} slices ({:.2} ms, max {:.2} ms / peak {:.2} ms), \
         +{d_cut} cut short, +{d_carried} items carried, +{d_defers} frame defers, largest backlog {window_max_backlog} (peak {all_max_backlog}), \
         +{d_hard_cap} hard-cap finishes (total {total_slices} slices / {:.2} ms, {total_cut} cut short, {total_carried} carried, {total_defers} defers, {total_hard_cap} hard-cap)",
        d_total_us as f64 / 1000.0,
        window_max_slice_us as f64 / 1000.0,
        all_max_slice_us as f64 / 1000.0,
        total_us as f64 / 1000.0,
    )
}

/// Emits one 5-second status line when `XIAOHU_SWEEP_BUDGET` or
/// `XIAOHU_SUBMIT_SWEEP_BUDGET` is active.
pub(crate) fn submit_sweep_budget_status_line() {
    let frame_budget_us = crate::perf_flags::sweep_budget_us();
    let submit_budget_us = crate::perf_flags::submit_sweep_budget_us();
    if frame_budget_us == 0 && submit_budget_us == 0 {
        return;
    }
    static PREV: Mutex<[u64; 6]> = Mutex::new([0; 6]);
    let total_cut = SWEEP_BUDGET_COUNTERS[SBC_CUT_SHORT].load(Relaxed);
    let total_carried = SWEEP_BUDGET_COUNTERS[SBC_ITEMS_CARRIED].load(Relaxed);
    let all_max = SWEEP_BUDGET_COUNTERS[SBC_LARGEST_BACKLOG].load(Relaxed);
    let total_hard_cap = SWEEP_BUDGET_COUNTERS[SBC_HARD_CAP].load(Relaxed);
    let window_max = SWEEP_BUDGET_COUNTERS[SBC_WINDOW_MAX_BACKLOG].swap(0, Relaxed);
    let total_slices = SWEEP_BUDGET_COUNTERS[SBC_SLICES].load(Relaxed);
    let total_us = SWEEP_BUDGET_COUNTERS[SBC_TOTAL_US].load(Relaxed);
    let all_max_slice_us = SWEEP_BUDGET_COUNTERS[SBC_MAX_SLICE_US].load(Relaxed);
    let window_max_slice_us = SWEEP_BUDGET_COUNTERS[SBC_WINDOW_MAX_SLICE_US].swap(0, Relaxed);
    let total_defers = SWEEP_BUDGET_COUNTERS[SBC_FRAME_DEFERS].load(Relaxed);
    let (d_cut, d_carried, d_hard_cap, d_slices, d_total_us, d_defers) = {
        let mut p = PREV.lock().unwrap_or_else(|e| e.into_inner());
        let dc = total_cut.saturating_sub(p[0]);
        let di = total_carried.saturating_sub(p[1]);
        let dh = total_hard_cap.saturating_sub(p[2]);
        let ds = total_slices.saturating_sub(p[3]);
        let du = total_us.saturating_sub(p[4]);
        let dd = total_defers.saturating_sub(p[5]);
        *p = [total_cut, total_carried, total_hard_cap, total_slices, total_us, total_defers];
        (dc, di, dh, ds, du, dd)
    };
    if frame_budget_us > 0 {
        tracing::info!(
            "{}",
            format_sweep_budget_line(
                frame_budget_us,
                d_slices,
                d_cut,
                d_carried,
                d_defers,
                window_max,
                all_max,
                d_hard_cap,
                d_total_us,
                window_max_slice_us,
                all_max_slice_us,
                total_slices,
                total_cut,
                total_carried,
                total_defers,
                total_hard_cap,
                total_us,
            )
        );
    } else {
        tracing::info!(
            "{}",
            format_submit_sweep_budget_line(
                submit_budget_us,
                d_cut,
                d_carried,
                window_max,
                all_max,
                d_hard_cap,
                total_cut,
                total_carried,
                total_hard_cap,
            )
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn format_epoch_narrow_line(
    when: &str,
    frames: f64,
    buf_bumps: u64,
    tex_registry_skipped: u64,
    tex_object_skipped: u64,
    total_buf: u64,
    total_tex_registry: u64,
    total_tex_object: u64,
) -> String {
    let denom = frames.max(1.0);
    let skipped = tex_registry_skipped.saturating_add(tex_object_skipped);
    let before = buf_bumps.saturating_add(skipped);
    let before_per_f = before as f64 / denom;
    let after_per_f = buf_bumps as f64 / denom;
    let skipped_per_f = skipped as f64 / denom;
    let pct = if before > 0 {
        skipped as f64 * 100.0 / before as f64
    } else {
        0.0
    };
    let total_skipped = total_tex_registry.saturating_add(total_tex_object);
    let total_before = total_buf.saturating_add(total_skipped);
    format!(
        "epoch narrow (XIAOHU_EPOCH_NARROW) when={when} frames={frames:.0}: \
         buffer_seq invalidations/frame before={before_per_f:.1} after={after_per_f:.1} \
         skipped={skipped_per_f:.1} ({pct:.1}% fewer: texevents={:.1}/f texobj={:.1}/f); \
         totals before={total_before} after={total_buf} skipped={total_skipped} \
         (texevents={total_tex_registry} texobj={total_tex_object})",
        tex_registry_skipped as f64 / denom,
        tex_object_skipped as f64 / denom,
    )
}

/// Emits one INFO summary line at run exit proving `XIAOHU_EPOCH_NARROW` ran
/// and reporting before/after buffer-epoch invalidations per frame. Silent when
/// the switch is off.
pub(crate) fn epoch_narrow_summary_line() {
    if !crate::perf_flags::epoch_narrow() {
        return;
    }
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if LOGGED.swap(true, Relaxed) {
        return;
    }
    let frames = crate::frame::current().max(1) as f64;
    let buf = EPOCH_NARROW_COUNTS[0].load(Relaxed);
    let tex_reg = EPOCH_NARROW_COUNTS[1].load(Relaxed);
    let tex_obj = EPOCH_NARROW_COUNTS[2].load(Relaxed);
    tracing::info!(
        "{}",
        format_epoch_narrow_line("exit", frames, buf, tex_reg, tex_obj, buf, tex_reg, tex_obj)
    );
}

#[cfg(test)]
pub(crate) static EPOCH_NARROW_TEST_LOCK: Mutex<()> = Mutex::new(());

/// Per-window breakdown for `XIAOHU_EPOCH_NARROW` during `XIAOHU_CARD_TIMES=1`
/// benchmark runs (shows parking vs city-drive windows separately). Silent when
/// `XIAOHU_EPOCH_NARROW` or `XIAOHU_CARD_TIMES` is off.
pub(crate) fn epoch_narrow_window_line(frames: f64) {
    if !crate::perf_flags::epoch_narrow() || !crate::cardzones::is_on() {
        return;
    }
    static PREV: Mutex<[u64; 3]> = Mutex::new([0; 3]);
    let buf = EPOCH_NARROW_COUNTS[0].load(Relaxed);
    let tex_reg = EPOCH_NARROW_COUNTS[1].load(Relaxed);
    let tex_obj = EPOCH_NARROW_COUNTS[2].load(Relaxed);
    let (d_buf, d_reg, d_obj) = {
        let mut p = PREV.lock().unwrap_or_else(|e| e.into_inner());
        let d = (
            buf.saturating_sub(p[0]),
            tex_reg.saturating_sub(p[1]),
            tex_obj.saturating_sub(p[2]),
        );
        *p = [buf, tex_reg, tex_obj];
        d
    };
    tracing::info!(
        "{}",
        format_epoch_narrow_line("window", frames, d_buf, d_reg, d_obj, buf, tex_reg, tex_obj)
    );
}

/// What [`carry`] made of a placed buffer view named whole in its record,
/// at the title's call: bytes of the fed heap, or why not.
#[derive(Clone, Copy)]
pub(crate) enum Way {
    /// Bytes of the fed heap: the record carries their place and no view
    /// is made.
    Bytes,
    /// Made as a view: typed; unordered access; its buffer or bytes not
    /// wholly in the fed heap (outside the graphics heap, or no heap fed).
    Typed,
    Unordered,
    Outside,
}

/// The counts of [`Way`]. The title's recording threads make tens of
/// thousands of these views a frame: each thread counts for itself and adds
/// to the totals [`ways::TOGETHER`] at a time (a report is short of what
/// threads still hold), and only where a report is printed (a diagnostics
/// build, or with the card's time, `crate::cardzones::times`), as
/// `crate::tablefill` counts.
pub(crate) mod ways {
    use std::cell::Cell;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use super::Way;

    const N: usize = Way::Outside as usize + 1;
    static TOTAL: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];

    struct Local {
        counts: [Cell<u64>; N],
        adds: Cell<u32>,
    }

    thread_local! {
        static LOCAL: Local = const { Local { counts: [const { Cell::new(0) }; N], adds: Cell::new(0) } };
    }

    /// A thread's counts go to the totals after this many.
    pub(crate) const TOGETHER: u32 = 256;

    #[inline]
    pub(crate) fn add(way: Way) {
        if !(cfg!(feature = "diagnostics") || crate::cardzones::times()) {
            return;
        }
        LOCAL.with(|l| {
            let c = &l.counts[way as usize];
            c.set(c.get() + 1);
            l.adds.set(l.adds.get() + 1);
            if l.adds.get() == TOGETHER {
                l.adds.set(0);
                for (total, mine) in TOTAL.iter().zip(&l.counts) {
                    match mine.replace(0) {
                        0 => {}
                        v => {
                            total.fetch_add(v, Relaxed);
                        }
                    }
                }
            }
        });
    }

    /// The counts since the last call with `seen`, per frame, as text.
    fn text(seen: &Mutex<[u64; N]>, frames: f64) -> String {
        let v: [f64; N] = {
            let mut seen = seen.lock().unwrap_or_else(|e| e.into_inner());
            std::array::from_fn(|i| {
                let now = TOTAL[i].load(Relaxed);
                let n = now.wrapping_sub(seen[i]);
                seen[i] = now;
                n as f64 / frames.max(1.0)
            })
        };
        let at = |w: Way| v[w as usize];
        format!(
            "{:.0} of bytes of the fed heap, no view made (their records carry the bytes' place); made as views: {:.0} \
             typed, {:.0} unordered, {:.0} outside the fed heap",
            at(Way::Bytes),
            at(Way::Typed),
            at(Way::Unordered),
            at(Way::Outside),
        )
    }

    /// The diagnostics report's line.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn line(frames: f64) {
        static SEEN: Mutex<[u64; N]> = Mutex::new([0; N]);
        tracing::debug!("  placed buffer views at the title's making per frame: {}", text(&SEEN, frames));
    }

    /// Behind the report of the card's time (`XIAOHU_CARD_TIMES`): the
    /// counts since the last report, `frames` being the frames of that time.
    pub(crate) fn report(frames: f64) {
        static SEEN: Mutex<[u64; N]> = Mutex::new([0; N]);
        tracing::info!(
            "placed buffer views at the title's making (XIAOHU_CARD_TIMES), per frame over {frames:.0} frames: {}",
            text(&SEEN, frames)
        );
    }
}

/// Counts for the report (diagnostics builds; nothing otherwise).
#[derive(Clone, Copy)]
#[allow(dead_code)]
enum N {
    /// Kept views made: table entries' buffer views, their texture views,
    /// placed buffer views, placed texture views (kept by address); the
    /// title's null views.
    Made = 0,
    Nulls = 4,
    /// Not staged: no staging slot free; the view's making refused, by
    /// what it views ([`refused_kind`]).
    Direct = 5,
    Refused = 6,
    /// The record names no view (any more); a kept view of placed memory
    /// found at a use with a change having met it.
    Gone = 12,
    Stale = 13,
    /// Changes and releases told; views they cleared; views met by a
    /// change while they were made.
    Releases = 14,
    Cleared = 15,
    MetWhileMade = 16,
    /// Let go by the sweep: kept views of the table, of placed memory.
    LetGo = 17,
    LetGoPlaced = 18,
    /// Views of per-frame memory: made at the title's making, its record
    /// carrying the slot; found and made at a bind (none carried); sets
    /// begun.
    Carried = 19,
    FallbackFound = 20,
    FallbackMade = 21,
    Sets = 22,
    /// Placed buffer views made, by [`memory_class`]: kept, carried.
    PlacedClass = 23,
    CarriedClass = 26,
    /// What the changes told looked at: kept views of the table with a
    /// range, views of per-frame memory; changes outside the memory of
    /// every view of per-frame memory; views kept by address and entries
    /// of placed textures with a range; the size classes of the range
    /// indexes searched (a class none of
    /// whose blocks a change touches is not).
    Looked = 29,
    LookedFramed = 30,
    PastFrames = 31,
    LookedPlaced = 32,
    Searched = 33,
    /// Entries of [`PLACED_TABLE`]: given at a view's write, a write of a
    /// record that had one, ended at their texture's leaving; binds of a
    /// record whose entry had ended.
    Named = 34,
    NamedAgain = 35,
    NamedEnded = 36,
    NamedGone = 37,
    /// Of those given or written again: views of pieces of streamed
    /// buffers.
    NamedPieces = 38,
    /// Ended and waiting for the lists that may name them ([`retire`]):
    /// kept views, sets of views of per-frame memory.
    EndedViews = 39,
    EndedSets = 40,
    /// Views kept by address a change met at its event ([`changed`]): each
    /// moved [`MOVED`].
    MetPlaced = 41,
    End = 42,
}

#[cfg(feature = "diagnostics")]
static COUNTS: [AtomicU64; N::End as usize] = [const { AtomicU64::new(0) }; N::End as usize];

fn count(n: impl Into<usize>) {
    count_n(n, 1);
}

#[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
fn count_n(n: impl Into<usize>, by: u64) {
    #[cfg(feature = "diagnostics")]
    COUNTS[n.into()].fetch_add(by, Relaxed);
}

impl From<N> for usize {
    fn from(n: N) -> usize {
        n as usize
    }
}

impl std::ops::Add<usize> for N {
    type Output = usize;
    fn add(self, k: usize) -> usize {
        self as usize + k
    }
}

/// The report's lines (diagnostics builds).
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    super::host::shifts_line(frames);
    super::shapes_line(frames);
    super::records_line(frames);
    let c: Vec<u64> = COUNTS.iter().map(|c| c.swap(0, Relaxed)).collect();
    let per = |n: usize| c[n] as f64 / frames;
    static SEEN: AtomicU64 = AtomicU64::new(0);
    let changes = SEQ.load(Relaxed);
    let changes = changes - SEEN.swap(changes, Relaxed);
    let mut kept = 0;
    for page in TABLE.0.iter().filter_map(OnceLock::get) {
        kept += page.iter().filter(|e| e.key.load(Relaxed) != 0).count();
    }
    let mut kept_named = 0;
    for page in PLACED_TABLE.0.iter().filter_map(OnceLock::get) {
        kept_named += page.iter().filter(|e| e.key.load(Relaxed) != 0).count();
    }
    let named = NAMED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |n| n.by_record.len());
    tracing::debug!(
        "  entries of views of placed memory whose end is told (placed textures, mip handles, pieces of streamed \
         buffers) per frame: {:.1} given at a view's write and {:.1} writes of a record that had one ({:.1} of both \
         views of pieces), {:.1} ended at the leaving of what they view, {:.1} binds of a record whose entry had \
         ended (named by its words); now {named} entries, {kept_named} with a kept view",
        per(N::Named.into()),
        per(N::NamedAgain.into()),
        per(N::NamedPieces.into()),
        per(N::NamedEnded.into()),
        per(N::NamedGone.into()),
    );
    // The views kept by address, by what they view and where: these are
    // the ones a bind still searches for ([`take_placed`]).
    {
        let mut views: Vec<(bool, bool, Option<u64>, [bool; 3])> = Vec::new();
        let mut in_pieces = 0u32;
        for shared in &SHARED {
            shared.0.lock().unwrap_or_else(|e| e.into_inner()).for_each_value(|k| {
                let texture = super::host::is_texture_view(&k.view);
                let unordered = matches!(k.view, View::Placed(true, ..));
                let copy = k.resolved.as_ref().map(|(copy, ..)| [copy.window(), copy.owned(), copy.fed()]);
                views.push((texture, unordered, k.range.map(|r| r.0), copy.unwrap_or([false; 3])));
            });
        }
        let [mut textures, mut unordered, mut in_buffer, mut window, mut owned, mut fed, mut unresolved] = [0u32; 7];
        for (texture, is_unordered, at, [is_window, is_owned, is_fed]) in &views {
            textures += u32::from(*texture);
            unordered += u32::from(*is_unordered);
            in_buffer += u32::from(at.is_some_and(|at| crate::shadow::extent(at).is_some()));
            in_pieces += u32::from(at.is_some_and(|at| crate::pieces::holds(at, 1)));
            window += u32::from(*is_window);
            owned += u32::from(*is_owned);
            fed += u32::from(*is_fed);
            unresolved += u32::from(!(*is_window || *is_owned || *is_fed) && !*texture);
        }
        tracing::debug!(
            "  views kept by address now (a bind searches for each): {} in all, {textures} of textures, {unordered} \
             unordered; {in_buffer} begin inside a title buffer registered at its address, {in_pieces} in the range of \
             the streamed buffers' pieces; by their host copy: \
             {window} a window of memory outside buffers, {owned} a buffer the GPU owns, {fed} the fed heap's, \
             {unresolved} of buffers with another copy or none resolved",
            views.len()
        );
    }
    let ranged = RANGED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, Ranged::len);
    let ranged_placed = RANGED_PLACED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, Ranged::len);
    let placed: usize =
        SHARED.iter().map(|m| m.0.lock().unwrap_or_else(|e| e.into_inner()).len()).sum();
    let (taken, back, slots) = heap().map_or((0, 0, 0), |h| {
        (h.next.load(Relaxed), h.free.lock().unwrap_or_else(|e| e.into_inner()).len(), h.slots)
    });
    let refused: u64 = c[N::Refused as usize..N::Refused as usize + 6].iter().sum();
    tracing::debug!(
        "  staged views per frame: {:.0} kept views made (table entries' buffer views {:.0} and texture views {:.0}, \
         placed buffer views {:.0} and placed texture views {:.0} kept by address, the title's null views {:.0}), {:.0} \
         made at a single slot (no staging slot), {:.0} refused by their making (shader views of textures {:.0} and of \
         buffers {:.0}, unordered views of textures {:.0} and of buffers {:.0}, placed buffer views {:.0}, placed \
         texture views {:.0}), {:.0} records naming no view; {:.1} changes and {:.1} releases of resources with views \
         told ({:.1} of the changes outside the memory of all views of per-frame memory; the changes searched {:.1} size \
         classes of the kept views' ranges and looked at {:.1} \
         kept views of table entries, {:.1} kept by address and {:.1} views of per-frame memory), {:.1} staged views \
         they cleared at the event and {:.1} kept by address they met at the event, {:.1} met by one while made, {:.1} \
         kept by address found met at a use; let go {:.1} \
         kept views of table entries and {:.1} kept by address (idle {IDLE_FRAMES} frames, or cleared); now {kept} kept \
         views of table entries ({ranged} with a range), {placed} kept by address ({ranged_placed} with a range), {taken} of \
         {slots} staging slots handed out ({back} given back)",
        per(N::Made + 0) + per(N::Made + 1) + per(N::Made + 2) + per(N::Made + 3) + per(N::Nulls.into()),
        per(N::Made + 0),
        per(N::Made + 1),
        per(N::Made + 2),
        per(N::Made + 3),
        per(N::Nulls.into()),
        per(N::Direct.into()),
        refused as f64 / frames,
        per(N::Refused + 0),
        per(N::Refused + 1),
        per(N::Refused + 2),
        per(N::Refused + 3),
        per(N::Refused + 4),
        per(N::Refused + 5),
        per(N::Gone.into()),
        changes as f64 / frames,
        per(N::Releases.into()),
        per(N::PastFrames.into()),
        per(N::Searched.into()),
        per(N::Looked.into()),
        per(N::LookedPlaced.into()),
        per(N::LookedFramed.into()),
        per(N::Cleared.into()),
        per(N::MetPlaced.into()),
        per(N::MetWhileMade.into()),
        per(N::Stale.into()),
        per(N::LetGo.into()),
        per(N::LetGoPlaced.into()),
    );
    let [alive, _, given_back, given] = SETS.each_ref().map(|n| n.load(Relaxed));
    let held: usize = {
        let open: Vec<Arc<FrameSet>> =
            OPEN_SETS.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(Weak::upgrade).collect();
        open.iter().map(|set| set.len()).sum()
    };
    tracing::debug!(
        "  views of per-frame memory per frame (placed buffer views in the title's graphics heap, in a slot of a \
         thread's set for the frame): {:.0} made at the title's making of the view, its record carrying the slot (in \
         the transient pool {:.0}, elsewhere in the graphics heap {:.0}); {:.0} made at a bind (no slot carried, or one \
         a change met) and {:.0} found again so; placed buffer views kept by address, by where their memory lies: \
         transient pool {:.0}, elsewhere in the graphics heap {:.0}, anywhere else {:.0}; {:.1} sets begun; now \
         {alive} sets not ended with {held} slots; since the start {given_back} sets given back with {given} slots",
        per(N::Carried.into()),
        per(N::CarriedClass + 0),
        per(N::CarriedClass + 1),
        per(N::FallbackMade.into()),
        per(N::FallbackFound.into()),
        per(N::PlacedClass + 0),
        per(N::PlacedClass + 1),
        per(N::PlacedClass + 2),
        per(N::Sets.into()),
    );
    let (waiting, live, oldest, serial) = {
        let order = ORDER.lock().unwrap_or_else(|e| e.into_inner());
        (order.ended.len(), order.live.len(), order.live.first().copied(), order.serial)
    };
    let oldest = oldest.map_or_else(|| "none".to_owned(), |first| format!("made live {} lists ago", serial - first));
    static SERIAL_SEEN: AtomicU64 = AtomicU64::new(0);
    let made_live = serial - SERIAL_SEEN.swap(serial, Relaxed);
    tracing::debug!(
        "  the order of lists (staged views are given back only when no list that may name them is live) per frame: \
         {:.0} lists made live, {:.0} kept views and {:.1} sets of views of per-frame memory ended; now {waiting} \
         wait, {live} lists are live, the oldest {oldest}",
        made_live as f64 / frames,
        per(N::EndedViews.into()),
        per(N::EndedSets.into()),
    );
    ways::line(frames);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn met_since_handles_coalesced_runs_and_eviction() {
        let mut log = VecDeque::new();
        let count = AtomicU64::new(0);
        for _ in 0..3 {
            append_change(&mut log, &count, (10, 20), false);
        }
        assert_eq!(log.len(), 1);
        assert!(met_in(&log, 0, (19, 21)));
        assert!(met_in(&log, 2, (10, 20)));
        assert!(!met_in(&log, 3, (10, 20)));
        assert!(!met_in(&log, 0, (0, 10)));
        assert!(!met_in(&log, 2, (20, 30)));

        append_change(&mut log, &count, (30, 40), true);
        log.pop_front();
        assert!(met_in(&log, 2, (0, 10)));
        assert!(!met_in(&log, 3, (0, 10)));
    }

    #[test]
    fn change_log_keeps_large_bursts_until_eviction() {
        let mut log = VecDeque::new();
        let count = AtomicU64::new(0);
        for i in 0..10_000 {
            append_change(&mut log, &count, (i, i + 1), false);
        }
        let changes = logged_changes(&log, 0, 10_000).unwrap();
        assert!(changes.ranges.into_iter().eq((0..10_000).rev().map(|i| (i, i + 1))));
        let over = LOG as u64 + 1;
        for i in 10_000..over {
            append_change(&mut log, &count, (i, i + 1), false);
        }
        assert!(logged_changes(&log, 0, over).is_none());
        assert_eq!(logged_changes(&log, 1, 2).unwrap().ranges, [(1, 2)]);
        assert_eq!(logged_changes(&log, over - 1, over).unwrap().ranges, [(over - 1, over)]);
    }

    #[test]
    fn change_log_repeats_reach_readers_inside_the_run() {
        let mut log = VecDeque::new();
        let count = AtomicU64::new(0);
        let range = (10, 20);
        for _ in 0..65_537 {
            append_change(&mut log, &count, range, false);
        }
        assert_eq!(count.load(SeqCst), 65_537);
        assert_eq!(log.len(), 1);
        append_change(&mut log, &count, range, true);
        assert_eq!(log.len(), 2);
        for (after, upto) in [(0, 1), (1, 2), (0, 65_537), (65_536, 65_537)] {
            let changes = logged_changes(&log, after, upto).unwrap();
            assert_eq!(changes.ranges, [range]);
            assert!(changes.taken.is_empty());
        }
        let changes = logged_changes(&log, 65_537, 65_538).unwrap();
        assert_eq!(changes.ranges, [range]);
        assert_eq!(changes.taken, [range]);
    }

    fn fake_kept(key: u64, range: Option<(u64, u64)>) -> Arc<Kept> {
        Arc::new(Kept {
            key,
            staged: Staged {
                slot: 0,
                index: 0,
                resource: None,
                #[cfg(feature = "diagnostics")]
                why: 0,
            },
            resolved: None,
            is_nothing: false,
            is_buffer_only: false,
            is_texture: false,
            is_noop_texture: false,
            store_ready: true,
            texture: None,
            range,
            stamp: 0,
            met: AtomicBool::new(false),
            used: AtomicU64::new(0),
            view: View::Constant(0, 256),
        })
    }

    fn init_page(table: &Table, page_idx: usize) {
        let _ = table.0[page_idx].get_or_init(|| (0..PAGE).map(|_| Entry::default()).collect());
    }

    fn put_entry(
        table: &Table,
        ranged: &Mutex<Option<Ranged<u32, u32>>>,
        idx: u32,
        used: u64,
        key_val: u64,
        range: Option<(u64, u64)>,
    ) {
        let e = table.entry(idx).expect("valid page index");
        e.used.store(used, Relaxed);
        if let Some((a, b)) = range {
            ranged
                .lock()
                .unwrap()
                .get_or_insert_with(Ranged::default)
                .insert(idx, 1, a, b);
        }
        let kept = fake_kept(key_val, range);
        // Write order matches `put_kept`: held entry, then `view`, then `key`.
        let view_ptr = Arc::as_ptr(&kept).cast_mut();
        *e.kept.lock().unwrap() = Some(kept);
        e.view.store(view_ptr, Release);
        e.key.store(key_val, Release);
    }

    #[test]
    fn incremental_stage_sweep_switch_defaults_off() {
        assert!(!parse_incremental_stage_sweep(None));
        assert!(!parse_incremental_stage_sweep(Some("")));
        for off in ["0", " 0 ", "off", "false", "no"] {
            assert!(!parse_incremental_stage_sweep(Some(off)), "{off:?}");
        }
        for on in ["1", " 1 ", "on", "ON", "true", "YES"] {
            assert!(parse_incremental_stage_sweep(Some(on)), "{on:?}");
        }
    }

    #[test]
    fn sweep_incremental_cursor_sweeps_quarter_and_wraps_cleanly() {
        let table = Table([const { OnceLock::new() }; PAGES]);
        let ranged = Mutex::new(None);
        let cursor = AtomicUsize::new(0);

        // Empty table returns 0 and leaves cursor unchanged.
        let mut retired = Vec::new();
        assert_eq!(sweep_table_incremental(&table, &ranged, N::LetGo, &cursor, 100, &mut retired), 0);
        assert!(retired.is_empty());

        // Sparse non-contiguous pages including the last page (`PAGES - 1`):
        // 8 allocated pages -> 8.div_ceil(4) = 2 pages swept per call.
        let pages = [0, 3, 7, 15, 31, 64, 512, PAGES - 1];
        for &p in &pages {
            init_page(&table, p);
            let idx = (p * PAGE) as u32;
            put_entry(&table, &ranged, idx, 10, 1, Some((0x1000 + p as u64 * 0x100, 0x1080 + p as u64 * 0x100)));
        }

        // 4 calls sweep 2 pages each = all 8 pages, wrapping cursor back to 0 after `PAGES - 1`.
        let expected_batches = [[0, 3], [7, 15], [31, 64], [512, PAGES - 1]];
        for (step, expected) in expected_batches.iter().enumerate() {
            retired.clear();
            let swept = sweep_table_incremental(&table, &ranged, N::LetGo, &cursor, 100, &mut retired);
            assert_eq!(swept, 2, "step {step} swept wrong page count");
            assert_eq!(retired.len(), 2, "step {step} retired wrong entries");
            for &p in expected {
                let idx = (p * PAGE) as u32;
                assert!(table.made(idx).unwrap().kept.lock().unwrap().is_none(), "page {p} not swept");
            }
        }
        // After sweeping `PAGES - 1`, cursor wrapped cleanly to 0.
        assert_eq!(cursor.load(Relaxed), 0);
        assert_eq!(ranged.lock().unwrap().as_ref().map_or(0, |r| r.len()), 0);

        // Repopulate page 0 and page 3: next sweep starts at 0 again and cleans them.
        put_entry(&table, &ranged, 0, 10, 2, None);
        put_entry(&table, &ranged, (3 * PAGE) as u32, 10, 2, None);
        retired.clear();
        assert_eq!(sweep_table_incremental(&table, &ranged, N::LetGo, &cursor, 100, &mut retired), 2);
        assert_eq!(retired.len(), 2);
        assert_eq!(cursor.load(Relaxed), 4);
    }

    #[test]
    fn stage_ready_preserves_fifo_and_waits_at_equal_serial() {
        let name = "stage_ready_preserves_fifo_and_waits_at_equal_serial";
        crate::host::alone_in_process::alone(module_path!(), name, &[], || {
            let mut order = Order {
                serial: 1,
                live: LiveSet::new(),
                ended: VecDeque::with_capacity(4),
            };
            let view = |key| Ended::Kept(fake_kept(key, None));
            let keys = |ready: Vec<Ended>| {
                ready
                    .iter()
                    .map(|e| match e {
                        Ended::Kept(k) => k.key,
                        Ended::Set(_) | Ended::Freed(_) => unreachable!(),
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(keys(order.retire_batch(vec![view(0)])), [0]);
            order.live.insert(1);
            assert!(order.retire_batch([view(1), view(2), view(3)]).is_empty());
            order.serial = 2;
            order.live.insert(2);
            assert!(order.retire_batch([view(4)]).is_empty());
            order.live.remove(&1);
            assert_eq!(keys(order.ready()), [1, 2, 3]);
            assert!(order.retire_batch([view(5)]).is_empty());
            order.serial = 3;
            order.live.insert(3);
            assert!(order.retire_batch([view(6)]).is_empty());
            order.live.remove(&2);
            assert_eq!(keys(order.ready()), [4, 5]);
            order.live.remove(&3);
            assert_eq!(keys(order.ready()), [6]);
            assert!(order.ended.is_empty());
        });
    }

    #[test]
    fn what_is_let_go_waits_for_the_lists_live_then_only() {
        let ran = Arc::new(AtomicU64::new(0));
        let then = || {
            let ran = ran.clone();
            Box::new(move || {
                ran.fetch_add(1, Relaxed);
            }) as Box<dyn FnOnce() + Send>
        };
        let mut order = Order {
            serial: 0,
            live: LiveSet::new(),
            ended: VecDeque::new(),
        };
        assert!(order.after_live(then()).is_some(), "nothing live: given back");
        assert!(order.ended.is_empty());

        order.serial = 1;
        order.live.insert(1);
        assert!(order.after_live(then()).is_none());
        // A list made live later was recorded without it.
        order.serial = 2;
        order.live.insert(2);
        assert!(order.ready().is_empty());
        assert_eq!(ran.load(Relaxed), 0);
        order.live.remove(&1);
        drop(order.ready());
        assert_eq!(ran.load(Relaxed), 1);
        assert!(order.ended.is_empty());
    }

    /// cargo test --release -p xiaohu-gpu --lib stage_ready_cost -- --ignored --nocapture
    #[test]
    #[ignore = "manual release benchmark"]
    fn stage_ready_cost() {
        for (n, wait) in [(4096, false), (65537, true)] {
            let mut samples = Vec::new();
            for _ in 0..16 {
                let mut order = Order {
                    serial: 1,
                    live: LiveSet::new(),
                    ended: VecDeque::new(),
                };
                let mut batch = (0..n)
                    .map(|_| Ended::Set(SetInner::default()))
                    .collect::<Vec<_>>();
                if wait {
                    order.live.insert(1);
                    assert!(order.retire_batch(std::mem::take(&mut batch)).is_empty());
                    order.live.clear();
                }
                let start = std::time::Instant::now();
                let ready = std::hint::black_box(if wait {
                    order.ready()
                } else {
                    order.retire_batch(batch)
                });
                samples.push(start.elapsed());
                assert_eq!(ready.len(), n);
            }
            samples.remove(0);
            samples.sort_unstable();
            eprintln!(
                "{n} waiting={wait} min/median/max {:?} {:?} {:?}",
                samples[0], samples[7], samples[14]
            );
        }
    }

    #[test]
    fn sweep_skips_ranged_lock_when_range_none_and_batches_past_reaped_from() {
        let table_a = Table([const { OnceLock::new() }; PAGES]);
        let table_b = Table([const { OnceLock::new() }; PAGES]);
        let ranged_a = Mutex::new(None);
        let ranged_b = Mutex::new(None);
        let cursor_a = AtomicUsize::new(0);
        let cursor_b = AtomicUsize::new(0);

        // 20 expired entries with `range == None` in `table_a`, and 20 in `table_b`.
        for i in 0..20u32 {
            put_entry(&table_a, &ranged_a, i, 10, 1, None);
            put_entry(&table_b, &ranged_b, i, 10, 1, None);
        }

        // Hold `ranged_a` across `sweep_table_incremental`: proves `range.is_none()` entries
        // do NOT attempt to acquire `ranged.lock()`.
        let _ranged_guard = ranged_a.lock().unwrap();
        let mut retired = Vec::new();
        assert_eq!(sweep_table_incremental(&table_a, &ranged_a, N::LetGo, &cursor_a, 100, &mut retired), 1);
        assert_eq!(sweep_table_incremental(&table_b, &ranged_b, N::LetGoPlaced, &cursor_b, 100, &mut retired), 1);
        drop(_ranged_guard);

        assert_eq!(retired.len(), 40);
        assert!(retired.len() >= REAPED_FROM);

        // Single batched `Order::retire_batch` produces all 40 in one `ready` Vec >= REAPED_FROM.
        let mut order = Order { serial: 5, live: LiveSet::new(), ended: VecDeque::new() };
        // While a live list exists, the batch waits together.
        order.live.insert(5);
        let ready_while_live = order.retire_batch(retired);
        assert!(ready_while_live.is_empty());
        assert_eq!(order.ended.len(), 40);

        // When the live list ends, all 40 become ready as one batch >= REAPED_FROM.
        order.live.remove(&5);
        let ready = order.ready();
        assert_eq!(ready.len(), 40);
        assert!(ready.len() >= REAPED_FROM);
    }

    #[test]
    fn oldest_began_is_the_least_frame_of_the_live_lists() {
        let mut live = LiveSet::new();
        assert_eq!(live.oldest_began(), u64::MAX);
        let begin = |live: &mut LiveSet, serial, frame| {
            live.insert(serial);
            live.note_began(serial, frame);
        };
        begin(&mut live, 1, 10);
        begin(&mut live, 2, 10);
        begin(&mut live, 3, 11);
        assert_eq!(live.oldest_began(), 10);
        live.remove(&1);
        assert_eq!(live.oldest_began(), 10, "list 2 was made live in frame 10 too");
        live.remove(&2);
        assert_eq!(live.oldest_began(), 11);
        // A thread that still records for the frame before.
        begin(&mut live, 4, 12);
        begin(&mut live, 5, 11);
        assert_eq!(live.oldest_began(), 11);
        live.remove(&3);
        assert_eq!(live.oldest_began(), 11, "list 5 counts frame 11, behind list 4");
        // The runs before the oldest live list's go.
        begin(&mut live, 6, 13);
        assert_eq!(live.began.front(), Some(&(4, 12)));
        for serial in [4, 5, 6] {
            live.remove(&serial);
        }
        assert_eq!(live.oldest_began(), u64::MAX);
    }

    /// A list that stays open longer than [`IDLE_FRAMES`] frames keeps the
    /// views it names in reach of a change: swept out of the index, a change
    /// of their memory would be told to nobody. Told, they go.
    #[test]
    fn sweep_leaves_a_view_a_live_list_names_in_reach_of_a_change() {
        let name = "sweep_leaves_a_view_a_live_list_names_in_reach_of_a_change";
        crate::host::alone_in_process::alone(module_path!(), name, &[], || {
            const KEY: u64 = (PLACED as u64) << (32 + KIND_SHIFT) | 77;
            let range = (0x9000, 0x9001);
            let mut live = Live::default();
            live.begin();
            let kept = fake_kept(KEY, Some(range));
            kept.used.store(now(), Relaxed);
            shard(KEY).lock().unwrap().insert(KEY, kept.clone());
            RANGED_PLACED.lock().unwrap().get_or_insert_with(Ranged::default).insert(KEY, kept.clone(), range.0, range.1);
            let handle = Taken::from_test_kept(&kept, Found::Fallback).placed_handle().unwrap();
            let words = moved();
            let there = || shard(KEY).lock().unwrap().get(&KEY).is_some();

            // The one sweep the process is due, and the budgeted one's shards.
            sweep_at(now() + 3 * IDLE_FRAMES);
            let mut retired = Vec::new();
            for s in 0..SHARDS {
                sweep_one_shared_shard(s, now() + 3 * IDLE_FRAMES, &mut retired);
            }
            assert!(there() && retired.is_empty(), "the live list names it");
            changed(range.0, range.1);
            assert_ne!(moved(), words, "the list's words must be taken again");
            // SAFETY: `kept` outlives `live`, which is live with the same serial.
            assert!(unsafe { resolve_placed_handle(handle, &live, false) }.is_none());

            // The list was told: the view goes, and waits for the list alone.
            let sweep_all = |retired: &mut Vec<Ended>| {
                for s in 0..SHARDS {
                    sweep_one_shared_shard(s, now() + 3 * IDLE_FRAMES, retired);
                }
            };
            sweep_all(&mut retired);
            assert!(!there());
            assert_eq!(retired.len(), 1);

            // One nothing met goes once no list is live.
            let other = fake_kept(KEY, Some(range));
            other.used.store(now(), Relaxed);
            shard(KEY).lock().unwrap().insert(KEY, other);
            sweep_all(&mut retired);
            assert!(there());
            live.end();
            sweep_all(&mut retired);
            assert!(!there());
            assert_eq!(retired.len(), 2);
        });
    }

    #[test]
    fn a_views_last_use_never_goes_back() {
        let used = AtomicU64::new(0);
        for (now, then) in [(12, 12), (11, 12), (13, 13)] {
            touch(&used, now);
            assert_eq!(used.load(Relaxed), then);
        }
    }

    #[test]
    fn sweep_prunes_exited_threads_and_keeps_the_live_mine() {
        let name = "sweep_prunes_exited_threads_and_keeps_the_live_mine";
        crate::host::alone_in_process::alone(module_path!(), name, &[], || {
            let live = MINE.with(Arc::downgrade);
            let dead = std::thread::spawn(|| MINE.with(Arc::downgrade)).join().unwrap();
            assert_eq!(MINES.lock().unwrap().len(), 2);
            sweep_at(SWEEP_FRAMES);
            let registry = MINES.lock().unwrap();
            assert_eq!(registry.len(), 1);
            assert!(registry[0].ptr_eq(&live));
            assert!(dead.upgrade().is_none());
        });
    }

    #[test]
    #[ignore = "requires a D3D12 device for the staging heap"]
    fn thread_exit_returns_only_unused_slots_after_the_last_mine_reference() {
        let name = "thread_exit_returns_only_unused_slots_after_the_last_mine_reference";
        crate::host::alone_in_process::alone(module_path!(), name, &[], || {
            let Some(host) = crate::host::host() else {
                eprintln!("skipped: no host GPU here");
                return;
            };
            let desc = D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: BLOCK,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                ..Default::default()
            };
            // SAFETY: the live device creates a heap of BLOCK descriptors of the requested type.
            let object: ID3D12DescriptorHeap = unsafe { host.device.CreateDescriptorHeap(&desc) }.unwrap();
            // SAFETY: object is live and step is queried for its descriptor type.
            let (start, step) = unsafe {
                (object.GetCPUDescriptorHandleForHeapStart(), host.device.GetDescriptorHandleIncrementSize(desc.Type))
            };
            use_region(&object, start.ptr, step, 0, BLOCK, None, None);
            assert!(region_in(&object));
            let heap = heap().unwrap();
            for held_by_sweep in [false, true] {
                let (used, set, held) = std::thread::spawn(move || {
                    let (used, set) = with_mine(|mine| (mine.slot(heap).unwrap(), Arc::downgrade(&mine.set)));
                    let held = held_by_sweep.then(|| MINES.lock().unwrap().last().unwrap().upgrade().unwrap());
                    (used, set, held)
                }).join().unwrap();
                if held_by_sweep {
                    assert!(heap.free.lock().unwrap().is_empty());
                    assert!(set.upgrade().is_some());
                }
                drop(held);
                let mut free = heap.free.lock().unwrap();
                free.sort_unstable();
                assert_eq!(*free, (0..BLOCK).filter(|&slot| slot != used).collect::<Vec<_>>());
                assert!(set.upgrade().is_none());
                free.push(used);
            }
        });
    }

    #[test]
    fn forget_retires_a_changed_view_outside_views_lock_after_last_live_list() {
        // Production table, range index, and list order are process globals.
        const CHILD: &str = "TEST_XIAOHU_FORGET_CHANGED_VIEW";
        if std::env::var_os(CHILD).is_none() {
            use std::io::Read;
            use std::process::{Command, Stdio};
            use std::time::{Duration, Instant};

            fn drain_pipe<R: Read + Send + 'static>(mut pipe: R) -> std::thread::JoinHandle<Vec<u8>> {
                std::thread::spawn(move || {
                    let mut out = Vec::new();
                    let _ = pipe.read_to_end(&mut out);
                    out
                })
            }

            let mut child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "descriptor::stage::tests::forget_retires_a_changed_view_outside_views_lock_after_last_live_list",
                ])
                .env(CHILD, "1")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("isolated GPU test subprocess started");
            let read_stdout = drain_pipe(child.stdout.take().expect("piped child stdout"));
            let read_stderr = drain_pipe(child.stderr.take().expect("piped child stderr"));
            let timeout = Duration::from_secs(20);
            let deadline = Instant::now() + timeout;
            let status = loop {
                match child.try_wait() {
                    Ok(Some(status)) => break Ok(Some(status)),
                    Ok(None) if Instant::now() >= deadline => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break Ok(None);
                    }
                    Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                    Err(err) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break Err(err);
                    }
                }
            };
            let stdout_bytes = read_stdout.join().unwrap_or_default();
            let stderr_bytes = read_stderr.join().unwrap_or_default();
            let stdout = String::from_utf8_lossy(&stdout_bytes);
            let stderr = String::from_utf8_lossy(&stderr_bytes);
            match status {
                Ok(Some(status)) => assert!(
                    status.success() && (stdout.contains("1 passed;") || stderr.contains("1 passed;")),
                    "isolated GPU test subprocess failed ({status})\nstdout:\n{stdout}\nstderr:\n{stderr}"
                ),
                Ok(None) => panic!(
                    "isolated GPU test subprocess timed out after {}s\nstdout:\n{stdout}\nstderr:\n{stderr}",
                    timeout.as_secs()
                ),
                Err(err) => panic!(
                    "waiting on isolated GPU test subprocess failed: {err}\nstdout:\n{stdout}\nstderr:\n{stderr}"
                ),
            }
            return;
        }

        let token = Box::new(1u8);
        let resource = std::ptr::from_ref(token.as_ref()) as usize;
        let [idx, generation] = super::super::VIEWS.lock().unwrap().entry(View::Shader(resource, None));
        let range = (0x2000, 0x2100);
        let mut live = Live::default();
        live.begin();
        put_entry(&TABLE, &RANGED, idx, 1, u64::from(generation) << 32, Some(range));
        let e = entry_made(idx).unwrap();
        let held = Arc::downgrade(e.kept.lock().unwrap().as_ref().unwrap());

        changed(range.0, range.1);
        assert_eq!(e.key.load(Acquire), 0);
        let old_count = super::super::ended_count();
        std::thread::scope(|scope| {
            let maker = e.kept.lock().unwrap();
            let release = scope.spawn(|| super::super::forget(resource));
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            // A concurrent maker holding `e.kept` must still be able to lock `VIEWS`
            // while release retires the staged entry.
            let table_unlocked = loop {
                if super::super::ended_count() != old_count
                    && let Ok(views) = super::super::VIEWS.try_lock()
                {
                    break views.list[idx as usize].1 != generation;
                }
                if std::time::Instant::now() >= deadline {
                    break false;
                }
                std::thread::yield_now();
            };
            drop(maker);
            release.join().unwrap();
            assert!(table_unlocked, "release held VIEWS while waiting for staged entry lock");
        });

        assert!(matches!(take_kept(idx, generation), Got::Gone));
        assert!(e.view.load(Acquire).is_null(), "released view pointer must be cleared");
        assert!(e.kept.lock().unwrap().is_none(), "released kept view must retire immediately, not wait for sweep");
        assert!(!RANGED.lock().unwrap().as_ref().is_some_and(|r| r.contains_key(&idx)));
        assert!(held.upgrade().is_some(), "kept view must remain alive while a list is live");
        live.end();
        assert!(held.upgrade().is_none(), "kept view must drop once the last live list ends");
    }

    #[test]
    fn forgot_retires_the_kept_view_at_once_instead_of_waiting_for_sweep() {
        let table = Table([const { OnceLock::new() }; PAGES]);
        let ranged = Mutex::new(None);
        let idx = 7u32;
        let generation = 3u32;
        let key_val = u64::from(generation) << 32;
        init_page(&table, idx as usize / PAGE);
        put_entry(&table, &ranged, idx, 10, key_val, Some((0x2000, 0x2100)));
        let e = table.made(idx).expect("page just initialized");
        assert!(!e.view.load(Acquire).is_null(), "put_entry must leave a view in place");

        // Wrong generation leaves the entry and its range index intact.
        assert!(forgot_in(&table, &ranged, idx, generation + 1).is_none());
        assert_eq!(e.key.load(Acquire), key_val);
        assert_eq!(e.used.load(Relaxed), 10);
        assert!(!e.view.load(Acquire).is_null());
        assert!(e.kept.lock().unwrap().is_some());
        assert_eq!(ranged.lock().unwrap().as_ref().map_or(0, |r| r.len()), 1);

        // Matching release retires the kept view immediately instead of waiting for sweep.
        let ended = forgot_in(&table, &ranged, idx, generation)
            .expect("matching generation should retire its kept view immediately");
        assert!(matches!(ended, Ended::Kept(_)));
        assert_eq!(e.key.load(Acquire), 0);
        assert_eq!(e.used.load(Relaxed), 0);
        assert!(e.view.load(Acquire).is_null());
        assert!(e.kept.lock().unwrap().is_none());
        assert_eq!(ranged.lock().unwrap().as_ref().map_or(0, |r| r.len()), 0);

        // Idempotent once already retired.
        assert!(forgot_in(&table, &ranged, idx, generation).is_none());

        // An entry whose published key was already cleared still retires its kept view.
        let idx2 = 8u32;
        put_entry(&table, &ranged, idx2, 12, key_val, Some((0x3000, 0x3100)));
        let e2 = table.made(idx2).expect("page already initialized");
        e2.key.store(0, Release);
        let ended2 = forgot_in(&table, &ranged, idx2, generation)
            .expect("cleared key must still retire held kept view");
        assert!(matches!(ended2, Ended::Kept(_)));
        assert_eq!(e2.used.load(Relaxed), 0);
        assert!(e2.view.load(Acquire).is_null());
        assert!(e2.kept.lock().unwrap().is_none());
        assert_eq!(ranged.lock().unwrap().as_ref().map_or(0, |r| r.len()), 0);
    }

    #[test]
    fn forgot_preserves_reused_entry_of_newer_generation() {
        let table = Table([const { OnceLock::new() }; PAGES]);
        let ranged = Mutex::new(None);
        let idx = 9u32;
        let old_gen = 3u32;
        let new_gen = 4u32;
        let new_key = u64::from(new_gen) << 32;
        init_page(&table, idx as usize / PAGE);
        // Simulate slot `idx` already reused at `new_gen` before the stale `old_gen` retirement runs.
        put_entry(&table, &ranged, idx, 25, new_key, Some((0x4000, 0x4100)));
        let e = table.made(idx).expect("page just initialized");

        assert!(forgot_in(&table, &ranged, idx, old_gen).is_none());
        assert_eq!(e.key.load(Acquire), new_key, "newer generation key must stay published");
        assert_eq!(e.used.load(Relaxed), 25, "newer generation used stamp must stay intact");
        assert!(!e.view.load(Acquire).is_null(), "newer generation view pointer must stay intact");
        assert!(
            e.kept.lock().unwrap().as_ref().is_some_and(|k| (k.key >> 32) as u32 == new_gen),
            "newer generation kept view must remain installed"
        );
        assert!(
            ranged.lock().unwrap().as_ref().is_some_and(|r| r.contains_key(&idx)),
            "newer generation range entry must stay indexed"
        );

        // Positive control: retiring the newer generation itself clears and returns it.
        let ended = forgot_in(&table, &ranged, idx, new_gen)
            .expect("matching newer generation must retire");
        assert!(matches!(ended, Ended::Kept(_)));
        assert_eq!(e.key.load(Acquire), 0);
        assert_eq!(e.used.load(Relaxed), 0);
        assert!(e.view.load(Acquire).is_null());
        assert!(e.kept.lock().unwrap().is_none());
        assert!(!ranged.lock().unwrap().as_ref().is_some_and(|r| r.contains_key(&idx)));
    }

    #[test]
    #[ignore = "manual release benchmark"]
    fn benchmark_stage_incremental_sweep() {
        use std::hint::black_box;
        use std::time::Instant;

        fn percentiles_us(samples: &mut [u64]) -> (f64, f64, f64) {
            samples.sort_unstable();
            let pick = |pct: usize| -> f64 {
                let idx = (samples.len() - 1) * pct / 100;
                samples[idx] as f64 / 1000.0
            };
            (pick(50), pick(95), pick(99))
        }

        const ALLOC_PAGES: usize = 32;
        const EXPIRED_PER_PAGE: usize = 8;
        const ROUNDS: usize = 128;

        // Baseline: full-table sweep + per-entry Order::retire_batch + unconditional ranged.lock().
        let old_table = Table([const { OnceLock::new() }; PAGES]);
        let old_ranged = Mutex::new(None);
        for p in 0..ALLOC_PAGES {
            init_page(&old_table, p);
        }
        let old_order = Mutex::new(Order { serial: 1, live: LiveSet::new(), ended: VecDeque::new() });
        let mut old_samples = Vec::with_capacity(ROUNDS);
        let mut old_allocs = 0usize;
        let mut old_bytes = 0usize;
        let mut old_max_pages = 0usize;
        let mut old_max_retired = 0usize;

        for round in 0..ROUNDS {
            for p in 0..ALLOC_PAGES {
                for j in 0..EXPIRED_PER_PAGE {
                    let idx = (p * PAGE + j) as u32;
                    put_entry(&old_table, &old_ranged, idx, 10, (round as u64) + 1, None);
                }
            }
            let t0 = Instant::now();
            let mut swept_pages = 0usize;
            let mut retired_n = 0usize;
            for (p, page) in old_table.0.iter().enumerate() {
                let Some(page) = page.get() else { continue };
                swept_pages += 1;
                for (n, e) in page.iter().enumerate() {
                    let used = e.used.load(Relaxed);
                    if used == 0 {
                        continue;
                    }
                    let key = e.key.load(Acquire);
                    if key != 0 && (used + IDLE_FRAMES >= 100 || e.key.compare_exchange(key, 0, AcqRel, Relaxed).is_err()) {
                        continue;
                    }
                    let Ok(mut held) = e.kept.try_lock() else { continue };
                    if e.key.load(Acquire) != 0 {
                        continue;
                    }
                    e.used.store(0, Relaxed);
                    e.view.store(std::ptr::null_mut(), Release);
                    if let Some(kept) = held.take() {
                        let ready = old_order.lock().unwrap().retire_batch(std::iter::once(Ended::Kept(kept)));
                        old_allocs += 1;
                        old_bytes += ready.capacity() * std::mem::size_of::<Ended>();
                        retired_n += 1;
                        black_box(ready);
                    }
                    if let Some(ranged) = old_ranged.lock().unwrap().as_mut() {
                        ranged.remove((p * PAGE + n) as u32);
                    }
                }
            }
            old_max_pages = old_max_pages.max(swept_pages);
            old_max_retired = old_max_retired.max(retired_n);
            old_samples.push(t0.elapsed().as_nanos() as u64);
        }

        // Patched: quarter-page incremental sweep + batched Order::retire_batch.
        let new_table = Table([const { OnceLock::new() }; PAGES]);
        let new_ranged = Mutex::new(None);
        for p in 0..ALLOC_PAGES {
            init_page(&new_table, p);
        }
        let cursor = AtomicUsize::new(0);
        let new_order = Mutex::new(Order { serial: 1, live: LiveSet::new(), ended: VecDeque::new() });
        let mut new_samples = Vec::with_capacity(ROUNDS);
        let mut new_allocs = 0usize;
        let mut new_bytes = 0usize;
        let mut new_max_pages = 0usize;
        let mut new_max_retired = 0usize;
        let mut retired = Vec::with_capacity(ALLOC_PAGES * EXPIRED_PER_PAGE);

        for round in 0..ROUNDS {
            for p in 0..ALLOC_PAGES {
                for j in 0..EXPIRED_PER_PAGE {
                    let idx = (p * PAGE + j) as u32;
                    put_entry(&new_table, &new_ranged, idx, 10, (round as u64) + 1, None);
                }
            }
            let t0 = Instant::now();
            retired.clear();
            let swept_pages = sweep_table_incremental(&new_table, &new_ranged, N::LetGo, &cursor, 100, &mut retired);
            let retired_n = retired.len();
            if !retired.is_empty() {
                let ready = new_order.lock().unwrap().retire_batch(retired.drain(..));
                new_allocs += 1;
                new_bytes += ready.capacity() * std::mem::size_of::<Ended>();
                black_box(ready);
            }
            new_max_pages = new_max_pages.max(swept_pages);
            new_max_retired = new_max_retired.max(retired_n);
            new_samples.push(t0.elapsed().as_nanos() as u64);
        }

        let (op50, op95, op99) = percentiles_us(&mut old_samples);
        let (np50, np95, np99) = percentiles_us(&mut new_samples);
        println!(
            "synthetic_ab_stage_sweep ({ROUNDS} rounds, {ALLOC_PAGES} alloc pages x {EXPIRED_PER_PAGE} expired): \
             old p50={op50:.2}us p95={op95:.2}us p99={op99:.2}us allocs={old_allocs} bytes={old_bytes} max_pages={old_max_pages} max_retired={old_max_retired} | \
             new p50={np50:.2}us p95={np95:.2}us p99={np99:.2}us allocs={new_allocs} bytes={new_bytes} max_pages={new_max_pages} max_retired={new_max_retired}"
        );
    }

    #[test]
    fn hot2a_stage_bounds_and_numbered_checks() {
        use std::hint::black_box;
        use std::time::Instant;

        // Verify seqlock graphics-heap bounding box rejects out-of-range addresses
        // and never rejects in-range addresses.
        let told = crate::regions::told();
        publish_graphics_heap_bounds(told, &[(0x2_0000_0000, 0x2_4000_0000), (0x3_0000_0000, 0x3_1000_0000)]);
        assert!(address_outside_graphics_heap_fast(0x1_0000_0000));
        assert!(!address_outside_graphics_heap_fast(0x2_0000_0000));
        assert!(!address_outside_graphics_heap_fast(0x2_8000_0000)); // between runs: conservative false -> falls through to with_mine
        assert!(!address_outside_graphics_heap_fast(0x3_0FFF_FFFF));
        assert!(address_outside_graphics_heap_fast(0x3_1000_0000));

        // Microbench: outside-heap fast check vs with_mine TLS+Mutex.
        let iters = 200_000usize;
        let t_old = Instant::now();
        let mut hits_old = 0usize;
        for _ in 0..iters {
            let addr = black_box(0x1_0000_0000u64);
            let inside = with_mine(|m| within(&m.heap, addr, addr + 1));
            hits_old += usize::from(inside);
        }
        let dt_old = t_old.elapsed();

        let t_new = Instant::now();
        let mut hits_new = 0usize;
        for _ in 0..iters {
            let addr = black_box(0x1_0000_0000u64);
            let outside = address_outside_graphics_heap_fast(addr);
            hits_new += usize::from(!outside);
        }
        let dt_new = t_new.elapsed();
        assert_eq!(hits_old, 0);
        assert_eq!(hits_new, 0);
        eprintln!(
            "BENCH_HOT2A stage_take_placed_outside_heap ({iters} calls): old_with_mine={:.2} ns/call new_fast_bounds={:.2} ns/call speedup={:.1}x",
            dt_old.as_nanos() as f64 / iters as f64,
            dt_new.as_nanos() as f64 / iters as f64,
            dt_old.as_secs_f64() / dt_new.as_secs_f64().max(1e-9),
        );
    }

    #[test]
    fn hot3a_stage_entry_and_kept_cache_line_layout() {
        use std::mem::offset_of;
        // Entry: key, view, used must sit contiguously in bytes 0..24.
        assert_eq!(offset_of!(Entry, key), 0);
        assert_eq!(offset_of!(Entry, view), 8);
        assert_eq!(offset_of!(Entry, used), 16);
        // Kept: key, staged, resolved, is_nothing, is_buffer_only must sit in cache line 0 (< 64 B).
        assert_eq!(offset_of!(Kept, key), 0);
        assert!(offset_of!(Kept, staged) < 64);
        assert!(offset_of!(Kept, resolved) < 64);
        assert!(offset_of!(Kept, is_buffer_only) < 64);
        assert!(offset_of!(Kept, is_texture) < 64);
        assert!(offset_of!(Kept, is_noop_texture) < 64);
        // Framed: slot, index, resolved must sit in cache line 0 ahead of cold View.
        assert_eq!(offset_of!(Framed, slot), 0);
        assert_eq!(offset_of!(Framed, index), 4);
        assert!(offset_of!(Framed, resolved) < 64);

        // Verify `kept_answering_probed` matches `kept_answering` for matching & mismatched keys.
        let entry = Entry::default();
        let kept = fake_kept((7u64 << 32) | 42, None);
        entry.view.store(Arc::as_ptr(&kept).cast_mut(), Release);
        let good_key = (7u64 << 32) | 0; // generation=7, index=0
        assert_eq!(
            kept_answering_probed(&entry, good_key, 7, None),
            kept_answering(&entry, good_key, 7, None)
        );
        assert!(kept_answering_probed(&entry, good_key, 7, None).is_some());
        assert_eq!(
            kept_answering_probed(&entry, good_key, 8, None),
            kept_answering(&entry, good_key, 8, None)
        );
        assert_eq!(
            kept_answering_probed(&entry, good_key | 1, 7, None),
            kept_answering(&entry, good_key | 1, 7, None)
        );
    }

    #[test]
    fn only_a_view_kept_by_an_address_is_a_noop_texture() {
        use super::super::host::{TextureSide, TextureUse};
        let bare = |placed| TextureUse { placed, side: TextureSide::default() };
        let at = Some((0x1_0000, 0x1_0001));
        assert!(noop_texture(Some(&bare(None)), at));
        assert!(!noop_texture(Some(&bare(None)), None), "nothing tells such a view of a host side it gets");
        assert!(!noop_texture(Some(&bare(Some(View::Shader(8, None)))), at));
        assert!(!noop_texture(None, at));
        let aliased = TextureUse { placed: None, side: TextureSide { alias: Some(8), ..TextureSide::default() } };
        assert!(!noop_texture(Some(&aliased), at));
    }

    #[test]
    fn recorder_fast_placed_handle_validates_fallback_and_met() {
        let mut live = Live::default();
        live.begin();

        let kept = Taken::test_kept((1u64 << 32) | 9, 321, true, true, View::Constant(0, 256));
        assert!(Taken::from_test_kept(&kept, Found::Table).placed_handle().is_none());
        assert!(Taken::from_test_kept(&kept, Found::Carried).placed_handle().is_none());

        let fallback = Taken::from_test_kept(&kept, Found::Fallback);
        let handle = fallback.placed_handle().expect("Fallback Kept produces a PlacedHandle");

        // SAFETY: `kept` outlives `live`, and `live` is live with the same serial.
        let resolved = unsafe { resolve_placed_handle(handle, &live, true) }
            .expect("un-met Kept resolves lock-free");
        assert_eq!(resolved.index(), 321);
        assert!(resolved.is_texture());
        assert!(resolved.is_noop_texture());
        assert_ne!(kept.used.load(Relaxed), 0, "touch_used stamps Kept::used");

        Taken::mark_test_kept_met(&kept);
        assert!(fallback.placed_handle().is_none());
        // SAFETY: `kept` is still alive; `met == true` must reject lock-free resolution.
        assert!(unsafe { resolve_placed_handle(handle, &live, false) }.is_none());

        live.end();
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    #[ignore = "requires a D3D12 device and its own process for the staging heap"]
    fn retired_slots_clear_the_descriptor_after_the_last_list() {
        use windows::core::Interface;
        let device = &crate::host::host().expect("D3D12 host").device;
        let desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: 3,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            ..Default::default()
        };
        // SAFETY: the heap has one reserved slot followed by our two staging slots.
        let heap_obj: ID3D12DescriptorHeap = unsafe { device.CreateDescriptorHeap(&desc) }.unwrap();
        let base = unsafe { heap_obj.GetCPUDescriptorHandleForHeapStart() };
        let step = unsafe { device.GetDescriptorHandleIncrementSize(desc.Type) };
        use_region(&heap_obj, base.ptr, step, 1, 2, None, None);
        let heap = heap().unwrap();
        assert!(region_in(&heap_obj));
        let buffer = crate::host::host().unwrap().upload_buffer(crate::hostmem::Pool::Bind, 256).unwrap().0;
        let object = buffer.as_raw() as usize;
        let raw = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV { NumElements: 64, Flags: D3D12_BUFFER_SRV_FLAG_RAW, ..Default::default() },
            },
        };
        let mut live = Live::default();
        live.begin();
        for slot in 0..2 {
            crate::byteviews::srv(device, &buffer, &raw, 4, cpu(heap, slot)).expect("staging slot must show the buffer");
        }
        let mut kept = fake_kept(0, None);
        let k = Arc::get_mut(&mut kept).unwrap();
        k.view = View::Shader(0, None);
        k.staged.index = heap.base;
        k.staged.resource = Some(buffer.clone());
        retire(Ended::Kept(kept));

        let mut placed = [0; 14];
        placed[0] = BUFFER;
        let set = FrameSet::new();
        set.add(heap, Framed {
            view: View::Placed(false, placed, [0; 16]), slot: 1, index: heap.base + 1,
            range: (0, 256), stamp: 0, resolved: None, store_ready: true, why: 0,
        }, Some(buffer.clone()));
        drop(set);
        assert!(heap.free.lock().unwrap().is_empty());
        let shown = || [0, 1].map(|slot| crate::shows::shown_object(cpu(heap, slot).ptr));
        assert_eq!(shown(), [Some(object); 2]);
        live.end();
        assert_eq!(*heap.free.lock().unwrap(), [0, 1]);
        assert_eq!(shown(), [None; 2], "free kept and per-frame slots still show a resource");
    }

    #[test]
    fn cpud_live_and_shard_checks_and_benches() {
        use std::hint::black_box;
        use std::time::Instant;

        // 1. Verify SharedShard cache-line alignment.
        assert_eq!(std::mem::align_of::<SharedShard>(), 64);

        // 2. Differential check of LiveSet (monotonic VecDeque) vs BTreeSet across
        //    FIFO, out-of-order, and duplicate inserts/removes.
        let mut ls = LiveSet::new();
        let mut bt = BTreeSet::new();
        for s in 1u64..=60 {
            ls.insert(s);
            bt.insert(s);
            assert_eq!(ls.first(), bt.first());
            assert_eq!(ls.len(), bt.len());
        }
        // Out-of-order remove from middle and front.
        for s in [1u64, 2, 15, 30, 3, 60, 4, 15] {
            ls.remove(&s);
            bt.remove(&s);
            assert_eq!(ls.first(), bt.first());
            assert_eq!(ls.len(), bt.len());
        }
        // Out-of-order insert + duplicate insert.
        for s in [5u64, 15, 100, 100, 25] {
            ls.insert(s);
            bt.insert(s);
            assert_eq!(ls.first(), bt.first());
            assert_eq!(ls.len(), bt.len());
        }

        // 3. Differential check of SharedBucket (`Empty` -> `Flat` -> `Map` spill -> `remove` -> `drain_idle`).
        let mut bucket = SharedBucket::empty();
        let mut ref_map: Map<Arc<Kept>> = Map::default();
        for k in 1u64..=24 {
            let kept = fake_kept(k * 17, None);
            kept.used.store(k, Relaxed);
            assert_eq!(bucket.insert(k * 17, kept.clone()).is_some(), ref_map.insert(k * 17, kept).is_some());
            assert_eq!(bucket.get(&(k * 17)).map(|a| a.key), ref_map.get(&(k * 17)).map(|a| a.key));
        }
        assert!(matches!(bucket, SharedBucket::Map(_)));
        assert_eq!(bucket.remove(&(5 * 17)).map(|a| a.key), ref_map.remove(&(5 * 17)).map(|a| a.key));
        let mut gone = Vec::new();
        bucket.drain_idle(15, u64::MAX, &mut gone);
        assert!(gone.iter().all(|k| k.used.load(Relaxed) + IDLE_FRAMES < 15));

        // 4. Microbench: `Live::begin` inline (`self.0 != 0`) vs `#[inline(never)]` `begin_legacy`.
        let mut live = Live(42);
        let l_iters = 2_000_000usize;
        let t_l_old = Instant::now();
        let mut l_old = 0u64;
        for _ in 0..l_iters {
            l_old = l_old.wrapping_add(black_box(&mut live).begin_legacy());
        }
        let dt_l_old = t_l_old.elapsed();
        let t_l_new = Instant::now();
        let mut l_new = 0u64;
        for _ in 0..l_iters {
            l_new = l_new.wrapping_add(black_box(&mut live).begin());
        }
        let dt_l_new = t_l_new.elapsed();
        assert_eq!(l_old, l_new);
        // Synthetic serial was never registered via `begin()`; clear before drop so
        // `Live::drop` never removes an unrelated parallel test's serial from `ORDER`.
        live.0 = 0;
        eprintln!(
            "BENCH_CPUD stage_live_begin ({l_iters} calls): old_ool={:.2} ns/call new_inline={:.2} ns/call speedup={:.2}x",
            dt_l_old.as_nanos() as f64 / l_iters as f64,
            dt_l_new.as_nanos() as f64 / l_iters as f64,
            dt_l_old.as_secs_f64() / dt_l_new.as_secs_f64().max(1e-9),
        );

        // 5. Microbench: `SharedBucket::Flat` (4 entries, real game avg ~3.9/shard) vs `SharedBucket::Map`.
        let keys = [0x1001_0001u64, 0x2002_0002, 0x3003_0003, 0x4004_0004];
        let mut flat = SharedBucket::empty();
        let mut map = Map::default();
        for &k in &keys {
            let kept = fake_kept(k, None);
            flat.insert(k, kept.clone());
            map.insert(k, kept);
        }
        let map_bucket = SharedBucket::Map(map);
        let s_iters = 1_000_000usize;
        let t_s_old = Instant::now();
        let mut s_old = 0u64;
        for i in 0..s_iters {
            let k = black_box(keys[i & 3]);
            if let Some(found) = map_bucket.get(&k) {
                s_old = s_old.wrapping_add(found.key);
            }
        }
        let dt_s_old = t_s_old.elapsed();
        let t_s_new = Instant::now();
        let mut s_new = 0u64;
        for i in 0..s_iters {
            let k = black_box(keys[i & 3]);
            if let Some(found) = flat.get(&k) {
                s_new = s_new.wrapping_add(found.key);
            }
        }
        let dt_s_new = t_s_new.elapsed();
        assert_eq!(s_old, s_new);
        eprintln!(
            "BENCH_CPUD stage_shared_bucket_4entries ({s_iters} calls): old_map={:.2} ns/call new_flat={:.2} ns/call speedup={:.2}x",
            dt_s_old.as_nanos() as f64 / s_iters as f64,
            dt_s_new.as_nanos() as f64 / s_iters as f64,
            dt_s_old.as_secs_f64() / dt_s_new.as_secs_f64().max(1e-9),
        );
    }

    #[test]
    fn cpui_ranged_fast_matches_legacy_and_microbench() {
        use std::hint::black_box;
        use std::time::Instant;

        let mut legacy = RangedLegacy::<u32, u32>::default();
        let mut fast = RangedFast::<u32, u32>::default();

        // Deterministic PRNG for differential testing across narrow + wide ranges,
        // same-range updates, range moves, removals, and boundary queries.
        let mut seed = 0x5EED_CAFE_1234_5678u64;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            seed
        };

        for step in 0..2_000u32 {
            let op = (next() >> 56) % 10;
            let id = ((next() >> 32) as u32) % 256;
            if op < 6 {
                let shift = ((next() >> 24) % 24) as u32;
                let base = (next() & 0x3FFF_FFFF) << 4;
                let len = (1u64 << shift).saturating_add((next() & 0xFF) << 4);
                let to = base.saturating_add(len);
                let g = step + 1;
                assert_eq!(legacy.insert(id, g, base, to), fast.insert(id, g, base, to));
                if op == 5 {
                    // Same-range update fast path
                    assert_eq!(legacy.insert(id, g + 1000, base, to), fast.insert(id, g + 1000, base, to));
                }
            } else if op < 8 {
                assert_eq!(legacy.remove(id), fast.remove(id));
            } else {
                // Mix narrow and wide queries
                let wide = op == 9;
                let q_start = (next() & 0x3FFF_FFFF) << 4;
                let q_len = if wide { 1u64 << 26 } else { (next() & 0xFFFF) + 1 };
                let q_end = q_start.saturating_add(q_len);
                let mut a = Vec::new();
                let mut b = Vec::new();
                legacy.meeting(q_start, q_end, |k, &v| a.push((k, v)));
                fast.meeting(q_start, q_end, |k, &v| b.push((k, v)));
                a.sort_unstable();
                b.sort_unstable();
                assert_eq!(a, b, "step={step} q=[{q_start:#x}, {q_end:#x}) wide={wide}");
            }
        }

        // Edge case: huge range (class 64) and adjacent block boundary spans.
        let mut l2 = RangedLegacy::<u32, u32>::default();
        let mut f2 = RangedFast::<u32, u32>::default();
        for (id, a, b) in [(1, 0, u64::MAX), (2, 4000, 4200), (3, 4096, 4200), (4, 4095, 4097)] {
            l2.insert(id, id * 10, a, b);
            f2.insert(id, id * 10, a, b);
        }
        for (qs, qe) in [(0, 10), (4090, 4100), (4096, 4097), (4000, 8192), (0, u64::MAX)] {
            let mut a = Vec::new();
            let mut b = Vec::new();
            l2.meeting(qs, qe, |k, &v| a.push((k, v)));
            f2.meeting(qs, qe, |k, &v| b.push((k, v)));
            a.sort_unstable();
            b.sort_unstable();
            assert_eq!(a, b, "edge q=[{qs}, {qe})");
        }

        // Microbenchmark: 4,000 existing ranges + 40,000 inserts (50% new/moved, 50% same-range refresh).
        const BASE_N: u32 = 4_000;
        const OPS: u32 = 40_000;
        let mut bl = RangedLegacy::<u32, u32>::default();
        let mut bf = RangedFast::<u32, u32>::default();
        for i in 0..BASE_N {
            let from = 0x10_0000_0000u64 + u64::from(i) * 4096;
            let to = from + 1024 + u64::from(i & 7) * 512;
            bl.insert(i, 1, from, to);
            bf.insert(i, 1, from, to);
        }

        let t0 = Instant::now();
        for op in 0..OPS {
            let id = op % BASE_N;
            let from = 0x10_0000_0000u64
                + u64::from(id) * 4096
                + if op & 1 == 0 { 0 } else { u64::from((op / BASE_N) & 3) * 64 };
            let to = from + 1024 + u64::from(id & 7) * 512;
            black_box(bl.insert(id, op, from, to));
        }
        let legacy_ns = t0.elapsed().as_nanos() as f64 / OPS as f64;

        let t1 = Instant::now();
        for op in 0..OPS {
            let id = op % BASE_N;
            let from = 0x10_0000_0000u64
                + u64::from(id) * 4096
                + if op & 1 == 0 { 0 } else { u64::from((op / BASE_N) & 3) * 64 };
            let to = from + 1024 + u64::from(id & 7) * 512;
            black_box(bf.insert(id, op, from, to));
        }
        let fast_ns = t1.elapsed().as_nanos() as f64 / OPS as f64;
        eprintln!(
            "CPUI_BENCH stage_ranged_insert (4k table, 40k ops): legacy={legacy_ns:.1} ns/call fast={fast_ns:.1} ns/call ({:.2}x)",
            legacy_ns / fast_ns.max(0.01)
        );
    }

    /// The three indexes of ranges give the same views, the same counts and
    /// (the two block-bucketed ones) the same order, over views that come, go
    /// and move between changes of every size: most of them views of one
    /// address, as those of placed textures and mip handles are.
    #[test]
    fn ranges_kept_in_order_answer_as_those_sorted_anew() {
        let mut legacy = RangedLegacy::<u32, u32>::default();
        let mut sorted = RangedFast::<u32, u32>::new(false);
        let mut ordered = RangedFast::<u32, u32>::new(true);
        let mut seed = 0x0DDB_1A5E_5EED_0001u64;
        let mut next = move |below: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % below
        };
        let mut wide = 0;
        for step in 0..60_000u32 {
            let id = next(3_000) as u32;
            match next(10) {
                0..=4 => {
                    let from = 0x10_0000_0000 + next(1 << 14) * 4096 + next(4) * 256;
                    let most = 1u64 << (4 + next(20));
                    let len = if next(5) == 0 { 1 + next(most) } else { 1 };
                    let was = legacy.insert(id, step, from, from + len);
                    assert_eq!(was, sorted.insert(id, step, from, from + len));
                    assert_eq!(was, ordered.insert(id, step, from, from + len));
                }
                5..=7 => {
                    let was = legacy.remove(id);
                    assert_eq!(was, sorted.remove(id));
                    assert_eq!(was, ordered.remove(id));
                }
                _ => {
                    let start = 0x10_0000_0000 + next(1 << 14) * 4096 - next(3);
                    let most = 1u64 << next(27);
                    let end = start + 1 + next(most);
                    wide += u32::from(end - start > 64);
                    let (mut a, mut b, mut c) = (Vec::new(), Vec::new(), Vec::new());
                    legacy.meeting(start, end, |id, &with| a.push((id, with)));
                    let looked = sorted.meeting(start, end, |id, &with| b.push((id, with)));
                    assert_eq!(looked, ordered.meeting(start, end, |id, &with| c.push((id, with))), "step {step}");
                    assert_eq!(b, c, "step {step}: [{start:#x}, {end:#x})");
                    a.sort_unstable();
                    b.sort_unstable();
                    assert_eq!(a, b, "step {step}: [{start:#x}, {end:#x})");
                }
            }
        }
        assert!(wide > 1_000, "{wide}");
        // Each class asked for is its views' ranges, no more and no fewer.
        assert!(ordered.ordered.iter().flatten().count() > 10);
        for (class, there) in ordered.ordered.iter().enumerate() {
            let Some(there) = there else { continue };
            let of_class = |&(&id, &(_, from, to)): &(&u32, &(u32, u64, u64))| {
                (RangedLegacy::<u32, u32>::class(from, to) == class).then_some((from, id))
            };
            let want: BTreeSet<(u64, u32)> = ordered.by_id.iter().filter_map(|e| of_class(&e)).collect();
            assert_eq!(*there, want, "class {class}");
        }
        assert!(sorted.ordered.is_empty());
    }

    /// A view a storing stage cannot use ends out of its index: no change can
    /// tell a list that names its slot any more, so its end is counted, also
    /// when no other view is made for it.
    #[test]
    fn a_view_ended_for_a_storing_stage_is_counted() {
        let name = "a_view_ended_for_a_storing_stage_is_counted";
        crate::host::alone_in_process::alone(module_path!(), name, &[], || {
            // (Of no shape known: its view cannot be made again.)
            const KEY: u64 = (PLACED as u64) << (32 + KIND_SHIFT) | 78;
            let (i, generation) = (KEY as u32, (KEY >> 32) as u32);
            let range = (0xa000, 0xa100);
            let mut live = Live::default();
            live.begin();
            let put = |met: bool| {
                let mut kept = fake_kept(KEY, Some(range));
                let k = Arc::get_mut(&mut kept).unwrap();
                k.store_ready = false;
                k.met = AtomicBool::new(met);
                shard(KEY).lock().unwrap().insert(KEY, kept.clone());
                RANGED_PLACED.lock().unwrap().get_or_insert_with(Ranged::default).insert(KEY, kept.clone(), range.0, range.1);
                kept
            };
            let kept = put(false);
            let words = moved();
            // A stage that only reads takes it, and the list keeps the handle.
            let Got::Staged(taken) = take_placed(i, generation, true) else { panic!("the view is there") };
            let handle = taken.placed_handle().unwrap();
            assert_eq!(moved(), words);

            crate::draw::test_shader_stores(true);
            assert!(matches!(take_placed(i, generation, true), Got::Gone));
            crate::draw::test_shader_stores(false);
            assert!(!RANGED_PLACED.lock().unwrap().as_ref().unwrap().contains_key(&KEY));
            assert!(kept.met.load(Relaxed));
            assert_eq!(moved(), words + 1, "the list's words must be taken again");
            // SAFETY: `kept` outlives `live`, which is live with the same serial.
            assert!(unsafe { resolve_placed_handle(handle, &live, false) }.is_none());

            // One a change met was counted by the change.
            let _met = put(true);
            assert!(matches!(take_placed(i, generation, true), Got::Gone));
            assert_eq!(moved(), words + 1);
            live.end();
        });
    }

    /// A look at the bounds during their writing never takes an address inside
    /// for one outside.
    #[test]
    fn the_heaps_bounds_are_read_whole() {
        crate::host::alone_in_process::alone(module_path!(), "the_heaps_bounds_are_read_whole", &[], || {
            let told = crate::regions::told();
            // The address lies in the bounds of these reservations, and outside
            // those of others: read whole, neither says it is outside now.
            let bounds = [(told, [(0x1000, 0x3000)]), (told.wrapping_add(1), [(0x8000, 0x9000)])];
            const AT: u64 = 0x2000;
            let done = AtomicBool::new(false);
            std::thread::scope(|s| {
                for _ in 0..3 {
                    s.spawn(|| {
                        while !done.load(Relaxed) {
                            assert!(!address_outside_graphics_heap_fast(AT));
                        }
                    });
                }
                for n in 0..200_000 {
                    let (told, runs) = &bounds[n % 2];
                    publish_graphics_heap_bounds(*told, runs);
                }
                done.store(true, Relaxed);
            });
            publish_graphics_heap_bounds(told, &bounds[0].1);
            assert!(address_outside_graphics_heap_fast(0x9000));
        });
    }

    #[test]
    fn cpuj_stage_reap_weighted_unit_check_and_microbench() {
        let make_framed = |n: usize| -> Ended {
            let mut framed = Vec::with_capacity(n);
            for slot in 0..n as u32 {
                framed.push(Arc::new(Framed {
                    slot,
                    index: slot,
                    resolved: None,
                    range: (0, 64),
                    stamp: 0,
                    store_ready: true,
                    #[cfg(feature = "diagnostics")]
                    why: 0,
                    view: View::Shader(0, None),
                }));
            }
            Ended::Set(SetInner { slots: Vec::new(), resources: Vec::new(), framed })
        };
        let small = vec![make_framed(1)];
        let large = vec![make_framed(64)];
        assert_eq!(let_go_weight(&small), 2);
        assert!(let_go_weight(&small) < REAPED_FROM);
        assert_eq!(let_go_weight(&large), 65);
        assert!(let_go_weight(&large) >= REAPED_FROM);

        // Microbench inline drop of a 256-Framed Ended::Set vs weight check + offload eligibility
        const ROUNDS: usize = 200;
        let t0 = std::time::Instant::now();
        for _ in 0..ROUNDS {
            let ready = vec![make_framed(256)];
            drop(ready);
        }
        let inline_ns = t0.elapsed().as_nanos() as f64 / ROUNDS as f64;

        let sample = vec![make_framed(256)];
        let t1 = std::time::Instant::now();
        let mut acc = 0usize;
        for _ in 0..ROUNDS {
            acc += std::hint::black_box(let_go_weight(&sample));
        }
        let check_ns = t1.elapsed().as_nanos() as f64 / ROUNDS as f64;
        std::hint::black_box(acc);
        eprintln!(
            "CPUJ_BENCH stage_reap_weighted (256 Framed set): inline_drop={inline_ns:.1} ns/set -> weight_check={check_ns:.1} ns/set"
        );
    }

    #[test]
    fn budgeted_sweep_carries_over_across_submits_and_loses_nothing() {
        let mut q = BudgetedSweepQueue::new();
        let total_items: Vec<usize> = (0..10).collect();
        q.start_pass(100, total_items.clone());
        assert!(q.is_active());
        assert_eq!(q.remaining(), 10);

        let mut visited = Vec::new();
        let mut cut_count = 0usize;
        let mut carried_sum = 0usize;
        let mut largest_backlog = 0usize;

        // Each unit "costs" 100 us; budget is 250 us -> 3 units per slice (3, 3, 3, 1).
        for slice in 0..8 {
            if !q.is_active() {
                break;
            }
            let fake_elapsed = std::cell::Cell::new(0u64);
            let res = q.step(
                100 + slice as u64,
                250,
                SWEEP_HARD_CAP_SUBMITS,
                SWEEP_HARD_CAP_FRAMES,
                SWEEP_HARD_CAP_BACKLOG,
                || fake_elapsed.get(),
                |&item, pass_frame, pass_now| {
                    assert_eq!(pass_frame, 100);
                    assert_eq!(pass_now, 101);
                    visited.push(item);
                    fake_elapsed.set(fake_elapsed.get() + 100);
                },
            );
            assert!(!res.hard_cap_hit);
            if res.cut_short {
                cut_count += 1;
                carried_sum += res.remaining;
                largest_backlog = largest_backlog.max(res.remaining);
            }
        }

        assert!(!q.is_active());
        assert_eq!(q.remaining(), 0);
        assert_eq!(visited, total_items, "every unit must be visited exactly once in order");
        assert_eq!(cut_count, 3);
        assert_eq!(carried_sum, 7 + 4 + 1);
        assert_eq!(largest_backlog, 7);
    }

    #[test]
    fn budgeted_sweep_enforces_hard_cap_on_submits_frames_and_backlog() {
        // 1. Submit-count hard cap: budget=1 us forces 1 item/slice until max_carries=3 hits on slice 3.
        let mut q = BudgetedSweepQueue::new();
        q.start_pass(50, (0..10).collect());
        let mut visited = Vec::new();
        let mut slices = 0usize;
        let mut hard_caps = 0usize;
        while q.is_active() {
            slices += 1;
            let res = q.step(
                50,
                1,
                3, // max_carries
                100,
                100,
                || 10, // always over budget after first unit
                |&item, _, _| visited.push(item),
            );
            if res.hard_cap_hit {
                hard_caps += 1;
            }
        }
        assert_eq!(slices, 3, "must force-finish on the 3rd slice when max_carries=3");
        assert_eq!(hard_caps, 1);
        assert_eq!(visited, (0..10).collect::<Vec<_>>());

        // 2. Frame-age hard cap: jumping current_frame past max_frames forces immediate finish.
        let mut q2 = BudgetedSweepQueue::new();
        q2.start_pass(10, (0..6).collect());
        let mut visited2 = Vec::new();
        let res = q2.step(
            18, // age = 8 == max_frames
            1,
            100,
            8,
            100,
            || 10,
            |&item, _, _| visited2.push(item),
        );
        assert!(!res.cut_short);
        assert!(res.hard_cap_hit);
        assert_eq!(res.remaining, 0);
        assert!(!q2.is_active());
        assert_eq!(visited2, (0..6).collect::<Vec<_>>());

        // 3. Backlog-size hard cap: 12 items with max_backlog=4 must sweep down to 4 before stopping.
        let mut q3 = BudgetedSweepQueue::new();
        q3.start_pass(20, (0..12).collect());
        let mut visited3 = Vec::new();
        let res3 = q3.step(
            20,
            1,
            8,
            8,
            4,
            || 10,
            |&item, _, _| visited3.push(item),
        );
        assert!(res3.hard_cap_hit);
        assert!(res3.cut_short);
        assert_eq!(res3.processed, 8);
        assert_eq!(res3.remaining, 4);
        assert_eq!(visited3, (0..8).collect::<Vec<_>>());

        // Next submit finishes the carried 4 cleanly when budget permits.
        let res4 = q3.step(
            21,
            1000,
            8,
            8,
            4,
            || 0,
            |&item, _, _| visited3.push(item),
        );
        assert!(!res4.cut_short);
        assert!(!res4.hard_cap_hit);
        assert_eq!(res4.remaining, 0);
        assert_eq!(visited3, (0..12).collect::<Vec<_>>());
    }

    #[test]
    fn budgeted_sweep_status_line_formats_counters() {
        let line = format_submit_sweep_budget_line(500, 3, 140, 64, 96, 1, 12, 420, 2);
        assert!(line.contains("XIAOHU_SUBMIT_SWEEP_BUDGET=500 us"));
        assert!(line.contains("+3 sweeps cut short"));
        assert!(line.contains("+140 items carried"));
        assert!(line.contains("largest backlog 64 (peak 96)"));
        assert!(line.contains("+1 hard-cap finishes"));
    }

    #[test]
    fn epoch_narrow_isolates_buffer_seq_from_texture_changes() {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                crate::perf_flags::set_epoch_narrow_for_test(None);
            }
        }
        let _guard = EPOCH_NARROW_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _reset = Reset;

        // 1. Default OFF: buffer_seq() mirrors seq() on both texture and buffer changes.
        crate::perf_flags::set_epoch_narrow_for_test(Some(false));
        let off_b0 = buffer_seq();
        assert_eq!(off_b0, seq());
        placed_texture_changed(0x10_0000);
        assert!(buffer_seq() > off_b0);
        let off_b1 = buffer_seq();
        object_texture_changed(0x10_1000);
        assert!(buffer_seq() > off_b1);
        let off_b2 = buffer_seq();
        changed(0x10_2000, 0x10_2100);
        assert!(buffer_seq() > off_b2);

        // 2. ON (XIAOHU_EPOCH_NARROW=1): texture registry and texture object
        //    changes advance seq() and record into CHANGES/met_since without
        //    bumping buffer_seq(), while buffer changes advance both.
        crate::perf_flags::set_epoch_narrow_for_test(Some(true));
        let s0 = seq();
        let b0 = buffer_seq();
        let c_buf0 = EPOCH_NARROW_COUNTS[0].load(Relaxed);
        let c_reg0 = EPOCH_NARROW_COUNTS[1].load(Relaxed);
        let c_obj0 = EPOCH_NARROW_COUNTS[2].load(Relaxed);

        let tex_addr = 0x7000_0000_1000u64;
        placed_texture_changed(tex_addr);
        let s1 = seq();
        assert!(s1 > s0, "placed_texture_changed must advance shared seq()");
        assert_eq!(buffer_seq(), b0, "placed_texture_changed must not bump buffer_seq()");
        assert!(met_since(s0, (tex_addr, tex_addr + 1)));
        assert_eq!(EPOCH_NARROW_COUNTS[1].load(Relaxed), c_reg0 + 1);

        let obj_addr = 0x7000_0000_2000u64;
        object_texture_changed(obj_addr);
        let s2 = seq();
        assert!(s2 > s1, "object_texture_changed must advance shared seq()");
        assert_eq!(buffer_seq(), b0, "object_texture_changed must not bump buffer_seq()");
        assert!(met_since(s1, (obj_addr, obj_addr + 1)));
        assert_eq!(EPOCH_NARROW_COUNTS[2].load(Relaxed), c_obj0 + 1);

        // Buffer copy change MUST bump both buffer_seq() and seq().
        let buf_addr = 0x7000_0000_3000u64;
        changed(buf_addr, buf_addr + 0x100);
        let s3 = seq();
        assert!(s3 > s2);
        assert_eq!(buffer_seq(), b0 + 1, "changed() must bump buffer_seq()");
        assert!(met_since(s2, (buf_addr, buf_addr + 0x100)));
        assert_eq!(EPOCH_NARROW_COUNTS[0].load(Relaxed), c_buf0 + 1);

        // Taken buffer change MUST also bump both buffer_seq() and seq().
        let taken_addr = 0x7000_0000_4000u64;
        taken_changed(taken_addr, taken_addr + 0x200);
        let s4 = seq();
        assert!(s4 > s3);
        assert_eq!(buffer_seq(), b0 + 2, "taken_changed() must bump buffer_seq()");
        let log = changes_in(s3, s4).expect("recent changes in ring");
        assert!(log.taken.contains(&(taken_addr, taken_addr + 0x200)));
        assert_eq!(EPOCH_NARROW_COUNTS[0].load(Relaxed), c_buf0 + 2);
    }

    #[test]
    fn epoch_narrow_line_formats_before_after_rates() {
        let line = format_epoch_narrow_line("exit", 200.0, 500, 1200, 300, 500, 1200, 300);
        assert!(line.contains("XIAOHU_EPOCH_NARROW"));
        assert!(line.contains("when=exit frames=200"));
        assert!(line.contains("before=10.0 after=2.5 skipped=7.5 (75.0% fewer: texevents=6.0/f texobj=1.5/f)"));
        assert!(line.contains("totals before=2000 after=500 skipped=1500 (texevents=1200 texobj=300)"));
    }

    #[test]
    fn sweep_budget_status_line_formats_counts_and_ms() {
        let line = format_sweep_budget_line(
            500, 14, 3, 140, 5, 64, 96, 1, 2_450, 480, 620, 80, 12, 420, 19, 2, 18_300,
        );
        assert!(line.contains("XIAOHU_SWEEP_BUDGET=500 us"));
        assert!(line.contains("+14 slices (2.45 ms, max 0.48 ms / peak 0.62 ms)"));
        assert!(line.contains("+3 cut short"));
        assert!(line.contains("+140 items carried"));
        assert!(line.contains("+5 frame defers"));
        assert!(line.contains("largest backlog 64 (peak 96)"));
        assert!(line.contains("total 80 slices / 18.30 ms"));
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn prefetch_entry_skips_unmade_pages_and_out_of_range_indices() {
        let last = (PAGE * PAGES - 1) as u32;
        // Pick an out-of-range index and an unrecognized kind first: neither allocates.
        let oob = Record { i: last + 1, generation: 5, carried: [0; 5] };
        assert!(!prefetch_entry(&oob));
        assert!(!prefetch_entry(&Record { i: u32::MAX, generation: 5, carried: [0; 5] }));
        let other_kind = Record { i: 0, generation: 3 << KIND_SHIFT, carried: [0; 5] };
        assert!(!prefetch_entry(&other_kind));

        // Published TABLE page returns true and does not alter the entry's key.
        let entry = TABLE.entry(last).expect("last table entry in bounds");
        let before_key = entry.key.load(Relaxed);
        let valid_table = Record { i: last, generation: 7, carried: [0; 5] };
        assert!(prefetch_entry(&valid_table));
        assert_eq!(entry.key.load(Relaxed), before_key);

        // PLACED / MIP records with out-of-range carried indices return false.
        for kind in [PLACED, MIP] {
            let mut bad_placed = Record { i: 1, generation: kind << KIND_SHIFT, carried: [0; 5] };
            bad_placed.carried = entry_words(&bad_placed, u32::MAX, 1);
            assert!(!prefetch_entry(&bad_placed));

            let placed_entry = PLACED_TABLE.entry(last).expect("last placed entry in bounds");
            let before_gen = placed_entry.generation.load(Relaxed);
            let mut good_placed = Record { i: 1, generation: kind << KIND_SHIFT, carried: [0; 5] };
            good_placed.carried = entry_words(&good_placed, last, 1);
            assert!(prefetch_entry(&good_placed));
            assert_eq!(placed_entry.generation.load(Relaxed), before_gen);
        }
    }
}
