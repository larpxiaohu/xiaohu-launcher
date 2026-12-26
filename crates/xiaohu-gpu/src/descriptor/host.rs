//! Host descriptor heaps behind the title's shader-visible heaps (decision
//! 0007, step 3). A view heap holds the title's slots in the title's order
//! (slot `i` made from what the title wrote at slot `i`, when it writes it:
//! view creation and descriptor copies), for the indices shaders compute
//! into the heap; then the slots of the lists a draw's view tables are read
//! through (`crate::draw`, `table_lists`): a null slot, the single slots lists and root views take, and the
//! staged views (`super::stage`). A sampler heap holds the title's samplers
//! in the title's order, made again when a draw reads one through a table
//! and finds the slot changed.

use std::collections::BTreeMap;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Condvar, Mutex, Weak};

use crate::shadow::{BufferFailure, Shadow};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::{VIEW_TAG, View, view_at};
use crate::host::host;

mod poolslots;
pub(crate) use poolslots::note_placed;
use poolslots::PoolSlots;
mod stripes;
use stripes::Stripes;

#[cfg(feature = "diagnostics")]
fn sibling_slots<T>(
    kept: &[Mutex<Option<T>>],
    index: u32,
    mut same: impl FnMut(&T) -> bool,
) -> crate::host::SiblingSlots {
    let mut first = [0u32; 8];
    let mut count = 0;
    for (i, slot) in kept.iter().enumerate() {
        if i != index as usize
            && slot
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .is_some_and(|kept| same(kept))
        {
            if count < first.len() {
                first[count] = i as u32;
            }
            count += 1;
        }
    }
    crate::host::SiblingSlots {
        count,
        first,
        first_len: count.min(first.len()),
    }
}

#[cfg(all(test, feature = "diagnostics"))]
mod sibling_slots_tests {
    use super::sibling_slots;
    use std::sync::Mutex;

    #[test]
    fn zero_siblings_reports_zero_matches() {
        let kept = (0..5).map(|i| Mutex::new(Some(i))).collect::<Vec<_>>();
        let slots = sibling_slots(&kept, 2, |value| *value == usize::MAX);
        assert_eq!(slots.count, 0);
        assert_eq!(slots.first_len, 0);
        assert_eq!(slots.first, [0; 8]);
    }

    #[test]
    fn eight_siblings_are_reported_in_slot_order() {
        let kept = (0..9).map(|_| Mutex::new(Some(42))).collect::<Vec<_>>();
        let slots = sibling_slots(&kept, 4, |value| *value == 42);
        assert_eq!(slots.count, 8);
        assert_eq!(slots.first_len, 8);
        assert_eq!(slots.first, [0, 1, 2, 3, 5, 6, 7, 8]);
    }

    #[test]
    fn nine_siblings_count_all_but_report_only_the_first_eight() {
        let kept = (0..10).map(|_| Mutex::new(Some(42))).collect::<Vec<_>>();
        let slots = sibling_slots(&kept, 4, |value| *value == 42);
        assert_eq!(slots.count, 9);
        assert_eq!(slots.first_len, 8);
        assert_eq!(slots.first, [0, 1, 2, 3, 5, 6, 7, 8]);
    }
}

/// Only live buffer slots need a shadow. Store it under the same stripe
/// as the slot's record key, including slots first mirrored outside a pass.
#[repr(align(64))]
struct MadeStripe<T = Shadow>(Mutex<Installed<T>>);

struct Installed<T> {
    shown: crate::host::FastMap<u32, Arc<T>>,
    // A weak identity prevents address reuse without pinning a refused heap.
    refused: crate::host::FastMap<u32, (u64, Weak<T>)>,
}

impl<T> Default for Installed<T> {
    fn default() -> Self {
        Self { shown: Default::default(), refused: Default::default() }
    }
}

impl<T> Installed<T> {
    fn refused(&mut self, index: u32, key: u64, wanted: Option<*const T>) -> bool {
        let Some((record, backing)) = self.refused.get(&index) else { return false };
        if *record == key && wanted == Some(backing.as_ptr()) && backing.strong_count() != 0 {
            return true;
        }
        self.refused.remove(&index);
        false
    }

    fn current(&mut self, index: u32, key: u64, wanted: Option<&Arc<T>>) -> bool {
        let wanted = wanted.map(Arc::as_ptr);
        self.refused(index, key, wanted) || self.shown.get(&index).map(Arc::as_ptr) == wanted
    }

    /// Whether slot `index` shows exactly `copy` (the same copy, not an
    /// equal one). A slot that shows nothing shows no copy.
    fn shows(&self, index: u32, copy: &Arc<T>) -> bool {
        self.shown.get(&index).is_some_and(|shown| Arc::ptr_eq(shown, copy))
    }
}

// A hint only. The pending map is published and drained under its mutex.
// Clear before draining so a concurrent enqueue always gets another turn.
static HAS_PENDING_REBINDS: AtomicBool = AtomicBool::new(false);

/// Settle before taking any heap or stripe lock. Empty submissions leave the
/// request for the next batch, which can actually refresh the new copies.
pub(crate) fn handoff(settle: impl FnOnce(), drain: impl FnOnce()) {
    handoff_if(&HAS_PENDING_REBINDS, settle, drain);
}

fn handoff_if(pending: &AtomicBool, settle: impl FnOnce(), drain: impl FnOnce()) {
    if pending.load(Relaxed) {
        pending.store(false, Relaxed);
        settle();
        drain();
    }
}

#[derive(Clone, Copy)]
struct Pending {
    key: u64,
    watch: BufferWatch,
}

/// One outstanding refresh per slot. A newer swap supersedes the older one:
/// even a list recorded before both swaps can only see the last descriptor.
struct Swap<T> {
    generation: u64,
    shadow: Arc<T>,
    read: (u64, u64),
}

/// Checked submission-time reads as (installed copy, title address, bytes).
pub(crate) type Refreshes<T = Shadow> = Vec<(Arc<T>, u64, u64)>;

struct Access<T> {
    lists: usize,
    replacing: bool,
    readers: BTreeMap<u64, usize>,
    swaps: BTreeMap<u32, Swap<T>>,
}

struct BufferUsers<T = Shadow> {
    state: Mutex<Access<T>>,
    ready: Condvar,
    pending_rebinds: Mutex<BTreeMap<u32, Pending>>,
    swap_gen: AtomicU64,
    live_swaps: AtomicBool,
    #[cfg(test)]
    write_state_locks: AtomicU64,
}

impl<T> Default for BufferUsers<T> {
    fn default() -> Self {
        Self {
            state: Mutex::new(Access {
                lists: 0,
                replacing: false,
                readers: BTreeMap::new(),
                swaps: BTreeMap::new(),
            }),
            ready: Condvar::new(),
            pending_rebinds: Mutex::default(),
            swap_gen: AtomicU64::new(0),
            live_swaps: AtomicBool::new(false),
            #[cfg(test)]
            write_state_locks: AtomicU64::new(0),
        }
    }
}

/// A list keeps its original generation until reset, including repeat submissions.
pub(crate) struct BufferRead<T = Shadow> {
    users: Arc<BufferUsers<T>>,
    generation: u64,
}

struct Replacement<'a, T>(&'a BufferUsers<T>);

enum Selection<'a, T> {
    Keep { shadow: Option<Arc<T>>, retry: bool },
    Replace(Replacement<'a, T>, Option<Arc<T>>),
}

impl<T> BufferUsers<T> {
    fn read(self: &Arc<Self>) -> BufferRead<T> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        // Only a sole recorder's short CPU write closes admission. A submission
        // never closes it, even while waiting for the GPU.
        let mut state = self.ready.wait_while(state, |s| s.replacing).unwrap_or_else(|e| e.into_inner());
        let generation = self.swap_gen.load(Relaxed);
        *state.readers.entry(generation).or_default() += 1;
        state.lists += 1;
        BufferRead { users: self.clone(), generation }
    }

    fn select<'a>(&'a self, installed: Option<&Arc<T>>, wanted: Option<Arc<T>>) -> Selection<'a, T> {
        let changed = installed.map(Arc::as_ptr) != wanted.as_ref().map(Arc::as_ptr);
        if changed && let Some(permit) = self.try_replace(1) {
            return Selection::Replace(permit, wanted);
        }
        Selection::Keep { shadow: installed.cloned(), retry: changed }
    }

    fn try_replace(&self, own_reads: usize) -> Option<Replacement<'_, T>> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.lists != own_reads || state.replacing {
            return None;
        }
        state.replacing = true;
        Some(Replacement(self))
    }

    fn queue(&self, index: u32, pending: Pending, flag: &AtomicBool) {
        let mut queued = self.pending_rebinds.lock().unwrap_or_else(|e| e.into_inner());
        if queued.insert(index, pending).is_some() {
            return;
        }
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::REBIND_QUEUED, 1);
        flag.store(true, Relaxed);
    }

    fn pick(
        &self,
        installed: &mut Installed<T>,
        index: u32,
        pending: Pending,
        wanted: Option<Arc<T>>,
        flag: &AtomicBool,
    ) -> Selection<'_, T> {
        if installed.refused(index, pending.key, wanted.as_ref().map(Arc::as_ptr)) {
            return Selection::Keep { shadow: None, retry: false };
        }
        let selection = self.select(installed.shown.get(&index), wanted);
        if matches!(selection, Selection::Keep { retry: true, .. }) {
            self.queue(index, pending, flag);
        }
        selection
    }

    fn pending(&self) -> BTreeMap<u32, Pending> {
        let pending = std::mem::take(&mut *self.pending_rebinds.lock().unwrap_or_else(|e| e.into_inner()));
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::REBIND_DRAINED, pending.len() as u64);
        pending
    }

    fn has_swaps(&self) -> bool {
        // Acquire pairs with note_swaps. The making stripe serializes writers
        // of the same slot. Only By::Drain inserts into swaps, under the
        // submission lock shared with refreshes(), so it cannot miss an insert.
        self.live_swaps.load(Acquire)
    }

    fn note_swaps(&self, state: &Access<T>) {
        // Release under state pairs with has_swaps. The map stays locked
        // for every access, including pruning by the last older reader.
        self.live_swaps.store(!state.swaps.is_empty(), Release);
    }

    // Lock order: submitted -> making stripe -> state. Generation and log
    // are published together under state. The atomic is just a fast reject
    // on submission, serialized with all swaps by submitted.
    fn publish(
        &self,
        installed: &mut Installed<T>,
        index: u32,
        shown: Option<Arc<T>>,
        batch: Option<&mut Refreshes<T>>,
        read: Option<(u64, u64)>,
    ) {
        installed.refused.remove(&index);
        let old = match shown {
            Some(shadow) => installed.shown.insert(index, shadow),
            None => installed.shown.remove(&index),
        };
        let Some(batch) = batch else {
            // A later title write supersedes the logged descriptor too.
            if old.is_some() && self.has_swaps() {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                #[cfg(test)]
                self.write_state_locks.fetch_add(1, Relaxed);
                state.swaps.remove(&index);
                self.note_swaps(&state);
            }
            return;
        };
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let generation = self.swap_gen.fetch_add(1, Relaxed) + 1;
        state.swaps.remove(&index);
        if let (Some(shadow), Some(read)) = (installed.shown.get(&index), read) {
            batch.push((shadow.clone(), read.0, read.1));
            if state.lists != 0 {
                state.swaps.insert(index, Swap { generation, shadow: shadow.clone(), read });
            }
        }
        self.note_swaps(&state);
    }
}

impl<T> BufferRead<T> {
    /// Append the slots swapped after this recording sampled the heap.
    pub(crate) fn refreshes(&self, out: &mut Refreshes<T>) {
        if self.generation == self.users.swap_gen.load(Relaxed) || !self.users.has_swaps() {
            return;
        }
        let state = self.users.state.lock().unwrap_or_else(|e| e.into_inner());
        for swap in state.swaps.values().filter(|s| s.generation > self.generation) {
            out.push((swap.shadow.clone(), swap.read.0, swap.read.1));
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::SWAP_REPLAYED, 1);
        }
    }
}

impl<T> Drop for Replacement<'_, T> {
    fn drop(&mut self) {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner()).replacing = false;
        self.0.ready.notify_all();
    }
}

impl<T> Drop for BufferRead<T> {
    fn drop(&mut self) {
        let mut state = self.users.state.lock().unwrap_or_else(|e| e.into_inner());
        state.lists -= 1;
        if let Some(count) = state.readers.get_mut(&self.generation) {
            *count -= 1;
            if *count == 0 {
                state.readers.remove(&self.generation);
                let oldest = state.readers.keys().next().copied().unwrap_or(u64::MAX);
                state.swaps.retain(|_, swap| swap.generation > oldest);
                self.users.note_swaps(&state);
            }
        }
    }
}

impl Pending {
    // Use the ordinary placed-buffer maker without dereferencing a title
    // object that may already have been released. Its descriptor words are
    // identical, and the address and width came from the same record.
    fn for_submit(self, view: View) -> Option<View> {
        let unordered = matches!(view, View::Unordered(..));
        let words = match view {
            View::Placed(_, resource, _) if resource[0] == 1 => return Some(view),
            View::Shader(_, Some(words)) | View::Unordered(_, _, Some(words)) => words,
            _ => return None,
        };
        let (base, width) = self.watch.extent?;
        let mut resource = [0; 14];
        resource[0] = 1;
        resource[4] = width as u32;
        resource[5] = (width >> 32) as u32;
        let mut desc = [0; 16];
        desc[..10].copy_from_slice(&words);
        desc[10] = base as u32;
        desc[11] = (base >> 32) as u32;
        Some(View::Placed(unordered, resource, desc))
    }
}

/// Only issued on a list's first use of this heap, before its first indexed
/// draw, or ahead of a submission ([`HostHeap::pass_at_submission`]).
pub(crate) struct BufferPass<'a>(&'a HostHeap);

impl BufferPass<'_> {
    /// The record, installed shadow and decision to retry are one observation.
    pub(crate) fn pick_buffer(&self, index: u32, handle: u64) -> (Option<View>, BufferPick) {
        let mut pick = BufferPick::default();
        let view = self.0.make_from(index, handle, By::Draw, Again::Pick(&mut pick));
        (view, pick)
    }

    /// Like [`BufferPass::pick_buffer`] for the heap pass, batching COM
    /// retirements and freed-slot removals into `batch` when provided.
    pub(crate) fn pick_buffer_with_batch(
        &self,
        index: u32,
        handle: u64,
        batch: Option<&mut HeapResolveBatch>,
    ) -> (Option<View>, BufferPick) {
        let mut pick = BufferPick::default();
        let view = self
            .0
            .make_from_inner(index, handle, By::HeapPass, Again::Pick(&mut pick), false, true, false, false, batch, &mut None)
            .0;
        (view, pick)
    }
}

/// What the title slot actually shows, sampled under its making stripe.
/// A null descriptor has no shadow even if the lookup found a resource.
#[derive(Default)]
pub(crate) struct BufferPick {
    pub(crate) shadow: Option<Arc<crate::shadow::Shadow>>,
    pub(crate) watch: Option<BufferWatch>,
    pub(crate) entry: Option<u32>,
    pub(crate) retry: bool,
    pub(crate) held: bool,
}

/// Cache-line-isolated read-mostly `(start, end)` range for `HostHeap::heap_view`
/// (`XIAOHU_DESC_HEAP_VIEW_INLINE`), kept away from mutated atomics (`free`,
/// `too_long`, `has_changed`) so ~34k calls/frame never suffer false sharing.
#[repr(align(64))]
#[derive(Default)]
struct HeapViewRange([std::sync::atomic::AtomicU64; 2]);

/// Compact tag for the null descriptor kind currently resident in a title slot
/// (`0` = non-null or texture-specific null, `1` = null CBV, `2` = null buffer
/// SRV, `3` = null typed buffer UAV, `4` = default null 2D SRV, `5` = null
/// raw buffer UAV).
const NULL_KIND_OTHER: u8 = 0;
const NULL_KIND_CBV: u8 = 1;
const NULL_KIND_BUF_SRV: u8 = 2;
const NULL_KIND_BUF_UAV: u8 = 3;
const NULL_KIND_DEFAULT_SRV: u8 = 4;
const NULL_KIND_BUF_UAV_RAW: u8 = 5;
/// A null typed buffer UAV of float channels (the view it stands for has a float or normalized format).
const NULL_KIND_BUF_UAV_FLOAT: u8 = 6;

fn null_kind_buf_uav(view: &View) -> u8 {
    if null_uav_buffer_raw(view) {
        NULL_KIND_BUF_UAV_RAW
    } else if null_uav_format(unordered_format(view)) == DXGI_FORMAT_R32_FLOAT {
        NULL_KIND_BUF_UAV_FLOAT
    } else {
        NULL_KIND_BUF_UAV
    }
}

fn null_kind_for(view: &View) -> u8 {
    let is_buffer = |r: &usize| crate::resource::buffer_bytes(*r as crate::object::This).is_some();
    match view {
        View::Constant(..) => NULL_KIND_CBV,
        View::Placed(false, resource, _) if resource[0] == 1 => NULL_KIND_BUF_SRV,
        View::Shader(r, desc) if is_buffer(r) || desc.is_some_and(|d| d[1] == 1) => NULL_KIND_BUF_SRV,
        View::Placed(true, resource, _) if resource[0] == 1 => null_kind_buf_uav(view),
        View::Unordered(r, _, desc) if is_buffer(r) || desc.is_some_and(|d| d[1] == 1) => null_kind_buf_uav(view),
        _ => NULL_KIND_OTHER,
    }
}

/// Per-heap dirty slots, protected by the pending-work hint's mutex.
/// One summary bit per nonempty slot word lets ordinary drains emit slots in
/// order, visiting just one summary word per 4,096 heap slots.
enum BufferChanges {
    Set(std::collections::HashSet<u32>),
    Bitmap {
        words: Box<[u64]>,
        nonempty: Box<[u64]>,
        count: usize,
    },
}

impl BufferChanges {
    fn new(slots: u32, bitmap: bool) -> Self {
        if bitmap {
            let n = (slots as usize).div_ceil(64);
            Self::Bitmap {
                words: vec![0; n].into_boxed_slice(),
                nonempty: vec![0; n.div_ceil(64)].into_boxed_slice(),
                count: 0,
            }
        } else {
            Self::Set(Default::default())
        }
    }

    fn insert(&mut self, slot: u32) -> bool {
        match self {
            Self::Set(set) => {
                set.insert(slot)
            }
            Self::Bitmap { words, nonempty, count } => {
                let wi = slot / 64;
                let word = &mut words[wi as usize];
                let bit = 1 << (slot % 64);
                if *word == 0 {
                    nonempty[(wi / 64) as usize] |= 1 << (wi % 64);
                }
                if *word & bit == 0 {
                    *word |= bit;
                    *count += 1;
                    true
                } else { false }
            }
        }
    }

    fn drain(&mut self) -> Vec<u32> {
        match self {
            Self::Set(set) => std::mem::take(set).into_iter().collect(),
            Self::Bitmap { words, nonempty, count } => {
                let mut out = Vec::with_capacity(*count);
                if *count != 0 {
                    for (group, summary) in nonempty.iter_mut().enumerate() {
                        let mut pending = std::mem::take(summary);
                        while pending != 0 {
                            let wi = group * 64 + pending.trailing_zeros() as usize;
                            append_slot_word(&mut out, wi as u32, std::mem::take(&mut words[wi]));
                            pending &= pending - 1;
                        }
                    }
                }
                *count = 0;
                out
            }
        }
    }

    /// Full recovery also needs slots that are live but clean and slots that
    /// were dirty before disappearing. Union the two snapshots word by word and
    /// also return the dirty (written) slots in ascending order.
    fn take_live_and_written(&mut self, live: &[std::sync::atomic::AtomicU64]) -> (Vec<u64>, Vec<u32>) {
        let Self::Bitmap { words, nonempty, count } = self else {
            unreachable!("only view heaps using the slot bitmap take a full snapshot")
        };
        debug_assert_eq!(words.len(), live.len());
        let mut written = Vec::with_capacity(*count);
        if *count != 0 {
            for (group, summary) in nonempty.iter_mut().enumerate() {
                let mut pending = std::mem::take(summary);
                while pending != 0 {
                    let wi = group * 64 + pending.trailing_zeros() as usize;
                    append_slot_word(&mut written, wi as u32, words[wi]);
                    pending &= pending - 1;
                }
            }
        }
        let snapshot = words.iter_mut().zip(live).map(|(dirty, members)| {
            std::mem::take(dirty) | members.load(std::sync::atomic::Ordering::Acquire)
        }).collect();
        *count = 0;
        (snapshot, written)
    }

    #[cfg(test)]
    fn take_live_words(&mut self, live: &[std::sync::atomic::AtomicU64]) -> Vec<u64> {
        self.take_live_and_written(live).0
    }

    fn len(&self) -> usize {
        match self {
            Self::Set(set) => set.len(),
            Self::Bitmap { count, .. } => *count,
        }
    }

    #[cfg(feature = "diagnostics")]
    fn contains(&self, slot: &u32) -> bool {
        match self {
            Self::Set(set) => set.contains(slot),
            Self::Bitmap { words, .. } => words.get((*slot / 64) as usize)
                .is_some_and(|word| *word & (1 << (*slot % 64)) != 0),
        }
    }
}

fn append_slot_word(out: &mut Vec<u32>, wi: u32, mut word: u64) {
    while word != 0 {
        out.push(wi * 64 + word.trailing_zeros());
        word &= word - 1;
    }
}

/// Expand the snapshot after releasing both writer locks.
fn slots_from_words(words: &[u64]) -> Vec<u32> {
    let count = words.iter().map(|word| word.count_ones() as usize).sum();
    let mut slots = Vec::with_capacity(count);
    for (wi, &word) in words.iter().enumerate() {
        append_slot_word(&mut slots, wi as u32, word);
    }
    slots
}

#[derive(Default)]
struct BufferMembers {
    slots: std::collections::BTreeSet<u32>,
    recovery: Option<RecoveryWords>,
}

/// Detached dirty words. Union each with membership as of the snapshot cut,
/// before the first later write to that word or when the reader reaches it.
struct RecoveryWords {
    words: Box<[u64]>,
    captured: Box<[u64]>,
}

impl RecoveryWords {
    fn capture(&mut self, wi: usize, live: &std::sync::atomic::AtomicU64) {
        let mask = 1u64 << (wi % 64);
        let captured = &mut self.captured[wi / 64];
        if *captured & mask == 0 {
            self.words[wi] |= live.load(std::sync::atomic::Ordering::Acquire);
            *captured |= mask;
        }
    }
}

/// Single-slot reservation used by the slot-upkeep worker (`By::Ahead` and
/// `clear_returning_ahead`) so its host D3D12 descriptor writes run with
/// neither `SHADER_HEAPS` nor the slot's `made_locks` stripe held.
///
/// Only a caller targeting the exact reserved `index` waits for it (after
/// dropping its stripe mutex); every other slot on the same stripe proceeds
/// without blocking.
///
/// Lock order: `made_locks[stripe]` -> `AheadSlot::state` (leaf mutex, never
/// blocks in `try_reserve` or `Drop`). `wait_not` / `wait_idle` are called only
/// after `made_locks[stripe]` has been dropped.
struct AheadSlot {
    /// Reserved slot index, or `u32::MAX` when idle.
    /// Release on reserve/clear pairs with Acquire in `is_reserved`.
    slot: std::sync::atomic::AtomicU32,
    state: Mutex<u32>,
    done: std::sync::Condvar,
    #[cfg(test)]
    waiters: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    hook: Mutex<Option<Arc<dyn Fn(u32) + Send + Sync>>>,
}

struct AheadGuard<'a> {
    ahead: &'a AheadSlot,
    index: u32,
}

/// Owned reservation guard pinning `Arc<HostHeap>` across off-lock Phase 2/3
/// worker execution after `SHADER_HEAPS` has been dropped.
struct ArcAheadGuard {
    host: Arc<HostHeap>,
    index: u32,
}

pub(super) enum WaitAhead {
    Slot(u32),
    Idle,
}

pub(super) struct AheadMake {
    guard: ArcAheadGuard,
    handle: u64,
    prev_made: u64,
    key: u64,
    view: View,
    making: Option<crate::texevents::Making>,
    hosted: Arc<crate::texevents::Hosted>,
    texture: ID3D12Resource,
    words: [u32; 10],
}

pub(super) enum BeginAhead {
    Skip,
    Wait(Arc<HostHeap>, WaitAhead),
    Ready(AheadMake),
}

pub(super) struct AheadClear {
    guard: ArcAheadGuard,
    handle: u64,
    prev_made: u64,
}

pub(super) enum BeginReturning {
    Done,
    Wait(Arc<HostHeap>, WaitAhead),
    Clear(AheadClear),
    MakeAhead(AheadMake),
}

impl AheadSlot {
    fn new() -> Self {
        Self {
            slot: std::sync::atomic::AtomicU32::new(u32::MAX),
            state: Mutex::new(u32::MAX),
            done: std::sync::Condvar::new(),
            #[cfg(test)]
            waiters: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            hook: Mutex::new(None),
        }
    }

    #[inline]
    fn is_reserved(&self, index: u32) -> bool {
        // Acquire: pairs with Release in `try_reserve_raw` and `release`.
        index != u32::MAX && self.slot.load(std::sync::atomic::Ordering::Acquire) == index
    }

    fn try_reserve_raw(&self, index: u32) -> bool {
        if index == u32::MAX {
            return false;
        }
        let mut cur = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if *cur != u32::MAX {
            return false;
        }
        *cur = index;
        // Release: pairs with Acquire in `is_reserved`.
        self.slot.store(index, std::sync::atomic::Ordering::Release);
        true
    }

    fn try_reserve(&self, index: u32) -> Option<AheadGuard<'_>> {
        self.try_reserve_raw(index).then(|| AheadGuard { ahead: self, index })
    }

    fn release(&self, index: u32) {
        let mut cur = self.state.lock().unwrap_or_else(|e| e.into_inner());
        debug_assert_eq!(*cur, index);
        *cur = u32::MAX;
        // Release: pairs with Acquire in `is_reserved`.
        self.slot.store(u32::MAX, std::sync::atomic::Ordering::Release);
        drop(cur);
        self.done.notify_all();
    }

    fn wait_not(&self, index: u32) {
        if index == u32::MAX {
            return;
        }
        let mut cur = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while *cur == index {
            #[cfg(test)]
            self.waiters.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            cur = self.done.wait(cur).unwrap_or_else(|e| e.into_inner());
            #[cfg(test)]
            self.waiters.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
        }
    }

    fn wait_idle(&self) {
        let mut cur = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while *cur != u32::MAX {
            cur = self.done.wait(cur).unwrap_or_else(|e| e.into_inner());
        }
    }

    #[cfg(test)]
    fn fire_hook(&self, index: u32) {
        let hook = self.hook.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(hook) = hook {
            hook(index);
        }
    }
}

impl Drop for AheadGuard<'_> {
    fn drop(&mut self) {
        self.ahead.release(self.index);
    }
}

impl Drop for ArcAheadGuard {
    fn drop(&mut self) {
        self.host.ahead_slot.release(self.index);
    }
}

impl AheadMake {
    /// Runs Phase 2 (off-lock D3D12 `GetDesc` + `CreateShaderResourceView` /
    /// `null_for`) and Phase 3 (brief stripe publish) without touching the
    /// source descriptor memory or holding `SHADER_HEAPS`.
    pub(super) fn finish(self) -> Option<View> {
        let host = Arc::clone(&self.guard.host);
        let index = self.guard.index;
        let view = host.finish_make_ahead(
            index,
            self.handle,
            self.prev_made,
            self.key,
            self.view,
            self.making,
            self.hosted,
            self.texture,
            self.words,
        );
        drop(self.guard);
        view
    }
}

impl AheadClear {
    /// Runs Phase 2 (off-lock D3D12 `null_view` / `null_sampler`) and Phase 3
    /// (brief stripe publish) without touching the source descriptor memory or
    /// holding `SHADER_HEAPS`.
    pub(super) fn finish(self) {
        let host = Arc::clone(&self.guard.host);
        let index = self.guard.index;
        host.finish_clear_returning_ahead(index, self.handle, self.prev_made);
        drop(self.guard);
    }
}

pub(crate) struct HostHeap {
    pub(crate) heap: ID3D12DescriptorHeap,
    cpu: usize,
    /// The heap's first shader-visible handle (`GetGPUDescriptorHandleForHeapStart`).
    gpu: u64,
    step: u32,
    /// Slots mirroring the title's.
    count: u32,
    /// Dynamic slots from `dynamic_base` on: [`SINGLES`] in view heaps,
    /// none in sampler heaps.
    dynamic: u32,
    /// The first dynamic slot: the slot after the null slot that ends the
    /// title's ([`HostHeap::title_null`]).
    dynamic_base: u32,
    sampler: bool,
    /// View heaps: the title memory the raw view at the first dynamic slot
    /// shows, its first address and its end (both 0: no view), on a dedicated
    /// read-mostly cache line (`HostHeap::heap_view`), plus the one-time init
    /// mutex (`heap_view_tried`).
    heap_view_range: HeapViewRange,
    heap_view_tried: Mutex<bool>,
    /// The record (view index and generation) each slot was last made from
    /// ([`HostHeap::make_from`]). Protected per slot by the heap's fixed stripe mapping
    /// so all 8 recording threads do not serialize on one global mutex.
    stripes: Stripes,
    made_locks: Box<[MadeStripe]>,
    /// Set by the heap's first foreground buffer view pass
    /// ([`HostHeap::close_preresolve`]): the background pre-resolve worker
    /// makes no slot of this heap any more (unless safely re-armed during a
    /// non-3D loading gap under `XIAOHU_PRERESOLVE_WORLD_GATE`).
    preresolve_closed: AtomicBool,
    /// Set whenever pre-resolve may have materialized slots ahead of the next
    /// foreground pass (initial load or `XIAOHU_PRERESOLVE_WORLD_GATE` re-arm),
    /// cleared only after that foreground pass finishes publishing refreshes:
    /// forces sibling recorders on the transition frame to wait on `WHOLE_PASS`
    /// rather than bypassing via `XIAOHU_HEAP_PASS_CLAIM_EARLY`.
    preresolve_sync_pending: AtomicBool,
    ahead_slot: AheadSlot,
    made: Box<[std::sync::atomic::AtomicU64]>,
    /// Per-slot null descriptor kind (protected by the same stripe)
    /// so repeated `By::Write` buffer views skip redundant `null_for` driver calls.
    null_kind: Box<[std::sync::atomic::AtomicU8]>,
    /// The host resource each slot views, held while the slot does: shaders
    /// index heaps directly, so a slot the title has not rewritten since it
    /// released the resource may still be read, and a freed host resource
    /// read there is a GPU page fault (the console reads stale memory).
    kept: Arc<Vec<Mutex<Option<ID3D12Resource>>>>,
    /// The title slots whose `kept` may be placed in the title's alias pool
    /// (`XIAOHU_POOL_SLOT_MARKS`), written with it.
    pool_slots: PoolSlots,
    buffer_users: Arc<BufferUsers>,
    /// Lock-free 1-bit-per-dynamic-slot bitmap indicating whether `kept[dynamic_base + i]`
    /// currently holds `Some(_)` (`XIAOHU_DESC_RELEASE_BITMAP`), so `release` and
    /// `release_dynamic_batch` skip locking empty dynamic `kept` slots.
    dynamic_kept_bits: Box<[std::sync::atomic::AtomicU64]>,
    /// Where the search for free dynamic slots starts, and which are taken
    /// (by lists not yet reset).
    next: Mutex<(u32, Vec<bool>)>,
    /// How many dynamic slots are free (changed under `next`'s lock): with
    /// fewer than a taker needs, the search is not made.
    free: std::sync::atomic::AtomicU32,
    /// The shortest run that found no free slots since slots were last
    /// given back (changed under `next`'s lock; `u32::MAX`: none). Until
    /// something is given back the free runs only shrink, so a run of that
    /// length or longer is refused without the search, which walks the
    /// whole ring under the lock every taker needs. (A free run that lies
    /// across the place the search starts from is seen by neither.)
    too_long: std::sync::atomic::AtomicU32,
    /// View heaps: the bytes per element of the buffer view at each host
    /// slot (plus `VIEW_INTEGER`/`VIEW_SIGNED` bits), for shaders that pick a
    /// buffer by index or issue buffer atomics through typed integer views
    /// (`xiaohu_shader::emit::SLOT_STRIDES`): an upload buffer of
    /// `SLOT_STRIDES_COUNT` dwords, its GPU address and its mapped owner ([`Strides`]).
    strides: Option<(u64, std::sync::Arc<Strides>)>,
    /// View heaps: the bytes (0, 4, 8 or 12) by which the raw buffer view
    /// at each host slot begins before the console's view it was made from
    /// (`xiaohu_shader::emit::SLOT_SHIFTS`; 0 for any other view), written
    /// with the slot's descriptor ([`HostHeap::set_shift`]): as the
    /// stride table, `SLOT_STRIDES_COUNT` dwords, its GPU address and its
    /// mapping ([`Shifts`], which owns the backing buffer so clones such as
    /// `stage::REGION` never outlive its mapping). Every slot of the heap lies
    /// below that count.
    shifts: Option<(u64, std::sync::Arc<Shifts>)>,
    /// View heaps, with shift words: the two tables above in one ([`Joined`]).
    joined: Option<(u64, std::sync::Arc<Joined>)>,
    /// Title slots holding buffer views. Such a view gets its host slot
    /// (and its memory a host copy) only when something reads it: a draw
    /// through a table, or [`HostHeap::full_buffer_candidates`] for shaders
    /// that pick buffers from the whole heap. In bitmap mode the mutex guards
    /// whole-heap membership snapshots. Only diagnostics needs the tree then.
    buffers: Mutex<BufferMembers>,
    /// Serializes incremental full readers. Writers never take this lock.
    full_reader: Mutex<()>,
    /// Lock-free 1-bit-per-slot shadow of `buffers` membership so non-buffer
    /// views skip locking `buffers` and `changed`.
    is_buffer: Box<[std::sync::atomic::AtomicU64]>,
    /// View heaps: 1 bit per title slot, set while a buffer view slot the
    /// title freed is held back from its pool (`crate::slotfree`): lists in
    /// flight may still pick it by an index from before the free, so no
    /// making lets go of its host slot or its stride until the hold ends
    /// ([`HostHeap::buffer_slot_freeing`], [`HostHeap::buffer_slot_returning`]).
    buffer_held: Box<[std::sync::atomic::AtomicU64]>,
    /// Of those and of the slots that left the set: the ones written since
    /// [`HostHeap::buffer_changes`] last took them.
    changed: Mutex<PendingBufferSlots>,
    trace_pass_sources: bool,
    /// Lock-free hint that `changed` is non-empty.
    has_changed: std::sync::atomic::AtomicBool,
    /// Diagnostics: per slot (the title's, then the dynamic ones), why the
    /// placed texture view it was last made from reads nothing
    /// (`crate::nullviews`; 0: it reads its texture, or is no such view).
    #[cfg(feature = "diagnostics")]
    null_why: Vec<std::sync::atomic::AtomicU8>,
    /// Opt-in flicker telemetry (`XIAOHU_TEX_FLICKER_LOG=1`, `None` when off):
    /// per title slot, the frame when a real texture was last bound (bits 0..31;
    /// bit 31 set if the slot was subsequently freed/nulled).
    last_real_frame: Option<Vec<std::sync::atomic::AtomicU32>>,
}

// SAFETY: Every field is either an immutable value, an atomic, a Mutex, or a
// free-threaded D3D12 COM interface (`ID3D12DescriptorHeap` / `ID3D12Resource`).
// Recording threads already share `&HostHeap` concurrently across threads.
unsafe impl Send for HostHeap {}
// SAFETY: as above.
unsafe impl Sync for HostHeap {}

/// The key in `made` of a slot that shows a view made from its record while
/// that record names another texture now ([`HostHeap::make_from`]): a key
/// no record has (generation 0, which no record of a table entry carries
/// and no record of another kind can: their generations carry the kind's
/// bits), and not 0, which is a slot that shows nothing.
/// Value stored into `HostHeap::made[index]` at the end of `remake_retired`:
/// keeps `0` when the slot was deferred (`later`) or fell back to a null
/// descriptor (`!has_kept`) so `can_skip_same_write` (`XIAOHU_FAST_VIEW_COPY`)
/// and later `mirror` calls will rewrite the slot once a new resource exists.
#[inline]
fn retired_remake_made_value(later: bool, has_kept: bool, key: u64) -> u64 {
    if later || !has_kept { 0 } else { key }
}

/// A host slot's `made` sentinel meaning the slot still shows a texture from an
/// earlier record that has since changed (never equals a live record key, since
/// table generations start at 1 and inline kinds set the top two bits of
/// `generation`).
const REMADE_AWAY: u64 = u32::MAX as u64;

/// A slot's key in `made` taken away while the slot is written
/// ([`HostHeap::take_over`]). Dropped, a making that left the slot as it was
/// gives the key back; one that wrote the slot has stored another by then.
struct TakenOver<'a> {
    made: &'a AtomicU64,
    was: u64,
}

impl Drop for TakenOver<'_> {
    fn drop(&mut self) {
        let _ = self.made.compare_exchange(REMADE_AWAY, self.was, Release, Relaxed);
    }
}

/// Who makes a title slot's host slot ([`HostHeap::mirror_by`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum By {
    /// The title's write of the slot's record (a device call that makes or
    /// copies a view), on the thread that writes.
    Write,
    /// A draw that reads the slot through a table.
    Draw,
    /// A submission's drain, after the fills it sends ahead of its lists
    /// (`super::mirror_now`).
    Drain,
    /// The once-a-frame pass over the view heap's buffer views
    /// (`crate::draw::State::heap_buffers`), which updates `Picks` for this
    /// slot immediately from the mirrored view.
    HeapPass,
    /// The slot-upkeep worker, ahead of that drain (`super::upkeep`). Makes
    /// only a slot whose record names a texture of `crate::texevents`'
    /// registry that is made and whose copy every reader is ordered after
    /// (`crate::texevents::hold`, `ready_ahead`): such a making looks at no
    /// object of the title's ([`names_title_texture`]), places nothing and
    /// waits for nothing. Any other slot, and its hold, is left as it is.
    Ahead,
}

/// First notification for each distinct slot since the previous drain. An
/// overlapping later notification cannot increase the size of this pass.
struct PendingBufferSlots {
    slots: BufferChanges,
    sources: [u32; 5],
}

impl PendingBufferSlots {
    fn insert(&mut self, index: u32, by: Option<By>, trace: bool) {
        if self.slots.insert(index) && trace {
            let source = match by {
                Some(By::Write) => 0,
                Some(By::Drain | By::Ahead) => 1,
                Some(By::Draw) => 2,
                Some(By::HeapPass) => 3,
                None => 4, // title returned a slot to its view pool
            };
            self.sources[source] += 1;
        }
    }
}

/// Whether `HostHeap::note_buffer` must add a buffer slot to `HostHeap::changed`
/// even when the slot is already in `HostHeap::buffers`.
#[inline]
fn note_buffer_marks_existing(no_renote: bool, by: By, prev_made: u64) -> bool {
    !no_renote || matches!(by, By::Write | By::Drain | By::Ahead) || (by == By::Draw && prev_made != 0)
}

/// Whether `HostHeap::note_buffer` should add `index` to `HostHeap::changed`
/// after updating `HostHeap::buffers` (`is_buffer_now`: whether the new view is
/// a buffer view; `mutated`: whether `buffers.insert` or `buffers.remove`
/// returned `true`).
#[inline]
fn note_buffer_should_change(
    no_renote: bool,
    by: By,
    prev_made: u64,
    is_buffer_now: bool,
    mutated: bool,
) -> bool {
    if !no_renote {
        return is_buffer_now || mutated;
    }
    if by == By::HeapPass {
        return false;
    }
    if is_buffer_now {
        mutated || note_buffer_marks_existing(no_renote, by, prev_made)
    } else {
        mutated
    }
}

/// Whether a making of a title slot takes the slot's record for changed
/// ([`HostHeap::make_from`]).
enum Again<'a, T = Shadow> {
    /// Only if the record is not the one the slot was last made from.
    No,
    /// Whether it is or not ([`HostHeap::remake`]).
    Yes,
    /// As `Yes`, on a thread that did not write the record
    /// ([`HostHeap::remake_apart`]).
    Apart,
    /// Mirror and check the backing even when the record did not change.
    Pick(&'a mut BufferPick),
    /// An unchanged record whose previous backing was in flight.
    Rebind(Pending, &'a mut Refreshes<T>),
    /// As `Yes`, for a slot that has to let go of a resource placed in one
    /// of these heaps of replaced layouts of the alias pool
    /// ([`HostHeap::lets_go`]); nothing is made of any other.
    Placed(&'a [usize], &'a mut Refreshes<T>),
}

impl<'a, T> Again<'a, T> {
    fn batch(self, by: By) -> Option<&'a mut Refreshes<T>> {
        match (by, self) {
            (By::Drain, Self::Placed(_, batch) | Self::Rebind(_, batch)) => Some(batch),
            _ => None,
        }
    }
}

/// Whether `view` is of a texture the title may fill itself: a texture it
/// placed in memory, or a texture object.
pub(crate) fn is_texture_view(view: &View) -> bool {
    match view {
        View::Placed(false, resource, _) => resource[0] != 1,
        View::Shader(r, _) => crate::resource::buffer_bytes(*r as crate::object::This).is_none(),
        _ => false,
    }
}

/// Whether a slot made from a record that names `view`, and has not changed
/// since, shows what `view` names now. A view of an object does until the
/// title releases the object, which ends the view. One of an address never
/// ends, whatever comes to lie there: `copied` and `written` tell whether the
/// resource the slot shows is still the host copy of a title buffer at an
/// address, and of the texture the host writes there.
fn still_shows(view: &View, copied: impl FnOnce(u64) -> bool, written: impl FnOnce(u64) -> bool) -> bool {
    const BUFFER: u32 = 1;
    match view {
        View::Shader(..) | View::Unordered(..) => true,
        &View::Constant(address, _) => copied(address),
        View::Placed(_, resource, _) if resource[0] == BUFFER => {
            buffer_range(view).is_some_and(|(address, _)| copied(address))
        }
        View::Placed(_, _, desc) => written(u64::from(desc[10]) | u64::from(desc[11]) << 32),
        View::Sampler(_) | View::ConsoleSampler(_) => false,
    }
}

/// Whether the making of a slot from `view` looks at an object of the
/// title's: a view of an object, or of a texture placed in memory, which is
/// made as a view of the title texture that lies there (`placed_texture`).
/// Such a making is safe only where the title cannot release the object
/// meanwhile (its own write of the record, a draw that reads the slot).
fn names_title_texture(view: &View) -> bool {
    const BUFFER: u32 = 1;
    match view {
        View::Shader(..) | View::Unordered(..) => true,
        View::Placed(_, resource, _) => resource[0] != BUFFER,
        View::Constant(..) | View::Sampler(_) | View::ConsoleSampler(_) => false,
    }
}

/// Buffer views refused by validation or creation since the start.
pub(crate) static REFUSED_VIEWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether the host device is gone, and why (the first time it is asked
/// after that): for passes that make many views, to name the one that did
/// it.
pub(crate) fn device_removed() -> Option<String> {
    let host = host()?;
    // SAFETY: a plain query.
    let reason = unsafe { host.device.GetDeviceRemovedReason() };
    reason.err().map(|e| e.to_string())
}

/// Writes of title view-heap slots with a placed texture view and with a
/// view of a texture object, since the start (diagnostic counts).
pub(crate) static PLACED_TEXTURE_SLOTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) static OBJECT_TEXTURE_SLOTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Slots of a view heap the title gave back to its pool
/// ([`HostHeap::buffer_slot_freed`]), and those of them that held a buffer
/// view, since the last frame-rate line.
pub(crate) static FREED_SLOTS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Bytes per element of a buffer view and its integer-format kind flags
/// (`xiaohu_shader::emit::VIEW_INTEGER`, `VIEW_SIGNED`, and when `mark_atomic_int`
/// is true, `VIEW_ATOMIC_INT` exclusively on single-channel 32-bit `R32_UINT` (42)
/// and `R32_SINT` (43)) computed in a single [`view_elements`] parse; `None` if
/// `view` is not a buffer view.
fn view_stride_and_kind_with_atomic_flag(view: &View, mark_atomic_int: bool) -> Option<(u32, u32)> {
    use xiaohu_shader::emit::{VIEW_ATOMIC_INT, VIEW_INTEGER, VIEW_SIGNED};
    let (stride, raw, format) = view_elements(view)?;
    let bytes = if stride > 0 {
        stride
    } else if raw {
        1
    } else {
        crate::resource::element(format).map_or(0, |(bytes, _)| bytes as u32)
    };
    let kind = if stride == 0 && !raw {
        let base = match format {
            3 | 7 | 12 | 17 | 25 | 30 | 36 | 42 | 50 | 57 | 62 => VIEW_INTEGER,
            4 | 8 | 14 | 18 | 32 | 38 | 43 | 52 | 59 | 64 => VIEW_INTEGER | VIEW_SIGNED,
            _ => 0,
        };
        let atomic = if mark_atomic_int && matches!(format, 42 | 43) {
            VIEW_ATOMIC_INT
        } else {
            0
        };
        base | atomic
    } else {
        0
    };
    Some((bytes, kind))
}

/// Bytes per element of a buffer view and its integer-format kind flags
/// (`xiaohu_shader::emit::VIEW_INTEGER`, `VIEW_SIGNED`, and under [`table_atomics`]
/// `VIEW_ATOMIC_INT` for `R32_UINT` / `R32_SINT`); `None` if `view` is not a buffer view.
fn view_stride_and_kind(view: &View) -> Option<(u32, u32)> {
    view_stride_and_kind_with_atomic_flag(view, table_atomics())
}

#[cfg(test)]
fn view_stride(view: &View) -> Option<u32> {
    view_stride_and_kind(view).map(|(s, _)| s)
}

#[cfg(test)]
fn view_kind(view: &View) -> u32 {
    view_stride_and_kind(view).map_or(0, |(_, k)| k)
}

/// The `SLOT_STRIDES` dword for `view`: its element stride OR'ed with
/// `VIEW_INTEGER` / `VIEW_SIGNED` (and under [`table_atomics`], `VIEW_ATOMIC_INT`
/// for `R32_UINT`/`R32_SINT`) when it is a typed integer buffer view (0 for non-buffer views).
pub(crate) fn view_stride_word(view: &View) -> u32 {
    view_stride_and_kind(view).map_or(0, |(stride, kind)| stride | kind)
}

fn shift_for_stride_inner(shift: u32, stride_word: u32, enabled: bool) -> u32 {
    use xiaohu_shader::emit::VIEW_ATOMIC_INT;
    if !enabled {
        return shift;
    }
    if stride_word & VIEW_ATOMIC_INT != 0 {
        debug_assert_eq!(shift, 0, "typed R32_UINT/R32_SINT buffer view must have SLOT_SHIFTS == 0");
        0
    } else {
        shift
    }
}

/// With [`table_atomics`]: `SLOT_SHIFTS == 0` for any single-channel 32-bit integer
/// typed buffer view (`VIEW_ATOMIC_INT`), whose element index for `buffer_atomic_*`
/// is `off >> 2` relative to the start of the typed view. Elsewhere `shift` as it is.
pub(super) fn shift_for_stride(shift: u32, stride_word: u32) -> u32 {
    shift_for_stride_inner(shift, stride_word, table_atomics())
}

/// Buffer view descriptor fields that distinguish two host views over the same
/// byte range (`(unordered, raw, format, structure_byte_stride, buffer_flags)`);
/// `None` if `view` is not a buffer view.
pub(crate) fn buffer_view_key_fields(view: &View) -> Option<(bool, bool, u32, u32, u32)> {
    const BUFFER: u32 = 1;
    let (words, unordered): (&[u32; 10], bool) = match view {
        View::Shader(_, Some(d)) if d[1] == BUFFER => (d, false),
        View::Unordered(_, _, Some(d)) if d[1] == BUFFER => (d, true),
        View::Placed(unordered, resource, d) if resource[0] == BUFFER => {
            (d[..10].try_into().ok()?, *unordered)
        }
        _ => return None,
    };
    // SAFETY: buffer views' union members.
    Some(unsafe {
        if unordered {
            let d = uav_desc(words);
            let b = d.Anonymous.Buffer;
            let flags = b.Flags.0 as u32;
            (true, flags & D3D12_BUFFER_UAV_FLAG_RAW.0 as u32 != 0, d.Format.0 as u32, b.StructureByteStride, flags)
        } else {
            let d = srv_desc(words);
            let b = d.Anonymous.Buffer;
            let flags = b.Flags.0 as u32;
            (false, flags & D3D12_BUFFER_SRV_FLAG_RAW.0 as u32 != 0, d.Format.0 as u32, b.StructureByteStride, flags)
        }
    })
}

/// A buffer view's structure stride, whether it is raw, and its format;
/// `None` if `view` is not a buffer view.
fn view_elements(view: &View) -> Option<(u32, bool, u32)> {
    let (_, raw, format, stride, _) = buffer_view_key_fields(view)?;
    Some((stride, raw, format))
}

/// Host heaps' GPU ranges (start, bytes, bytes per slot, sampler), for
/// device-removed reports: a shader indexing a heap past its end faults.
static GPU_RANGES: Mutex<Vec<(u64, u64, u64, bool)>> = Mutex::new(Vec::new());

/// For device-removed reports: where host GPU address `va` lies against
/// the host descriptor heaps.
pub(crate) fn near_heaps(va: u64) -> String {
    let ranges = GPU_RANGES.lock().unwrap_or_else(|e| e.into_inner());
    let mut text = String::new();
    for &(start, bytes, step, sampler) in ranges.iter() {
        let kind = if sampler { "sampler" } else { "view" };
        let place = if va < start {
            format!("{:#x} below", start - va)
        } else if va < start + bytes {
            format!("inside, slot {}", (va - start) / step)
        } else {
            format!("{:#x} past its end (slot {})", va - start - bytes, (va - start) / step)
        };
        text.push_str(&format!("; {kind} heap {start:#x}+{bytes:#x}: {place}"));
    }
    text
}

/// The host's limit for shader-visible view heaps on resource binding
/// tiers 1 and 2; tier 3 hardware may take more.
const PORTABLE_VIEWS: u32 = 1_000_000;

/// The size of every host view heap on a host that takes more than
/// [`PORTABLE_VIEWS`] (AMD): the title's heap (a little over 1,000,000
/// views in the retail game) plus the lists' slots ([`SINGLES`],
/// [`STAGED`]) fits, and the last slot is the null slot every view index at
/// or past it reads.
const UNCAPPED_VIEWS: u32 = 1 << 21;

/// Picks, once, the null slot at the end of every host view heap and tells
/// the translator now (`set_view_heap_limit`) instead of when the title's
/// heap is made: a shader keeps the limit it was translated with, and the
/// title makes 25 pipelines (their shaders translated at once) before it
/// makes its view heap. Called before a shader is translated and before a
/// view heap is made.
///
/// Every host clamps. A host that caps view heaps at [`PORTABLE_VIEWS`]
/// (NVIDIA) hung on a view index past the heap; one that does not (AMD
/// RDNA3, RX 7900 XT) took a page fault and removed the device on entering
/// the world: a compute program read view slot 16,777,088 (0xffff80) of a
/// heap of 1,507,328, past its end. Unclamped, that index is undefined on
/// any host.
///
/// When `heap-2097152` replacement shader variants are absent in the active
/// replacement folder, wide-heap Tier-3 GPUs (including Intel Arc / Xe) stay
/// at [`PORTABLE_VIEWS`] (`1,000,000`) so all replacement shaders match the
/// heap layout (`606,783` / `999,999`). Native Windows AMD also stays at
/// [`PORTABLE_VIEWS`] unless `XIAOHU_VIEW_HEAP=uncapped` / `VICTORY_VIEW_HEAP=uncapped`,
/// and under Wine any card does with `=portable` ([`view_heap_capped`]).
fn view_heap_caps(host: &crate::host::Host) -> (Option<i32>, Option<u32>) {
    (host.options().map(|options| options.ResourceBindingTier.0), host.max_view_descriptors())
}

/// Returns whether a shader-visible view heap of `wanted` descriptors can fit
/// within the reported D3D12 caps before calling `CreateDescriptorHeap` (which
/// emits D3D12 debug layer ID 645 on 1,000,000-capped adapters).
fn wide_view_heap_fits_caps(
    tier: Option<i32>,
    max_view_descriptors: Option<u32>,
    wanted: u32,
) -> bool {
    if let Some(max) = max_view_descriptors
        && max > 0
    {
        return max >= wanted;
    }
    if let Some(t) = tier
        && t < D3D12_RESOURCE_BINDING_TIER_3.0
    {
        return false;
    }
    true
}

/// Whether the view heaps stay at [`PORTABLE_VIEWS`] whatever the card takes: AMD's under
/// Windows unless `uncapped` is asked for; under Wine only where `portable` is, to spare the
/// memory of a machine that shares it with its graphics. The size is part of every
/// translation: shaders are prepared again after a change.
fn view_heap_capped(wine: bool, amd: bool, uncapped: bool, portable: bool) -> bool {
    if wine { portable } else { amd && !uncapped }
}

/// What `XIAOHU_VIEW_HEAP` says, or its alias where that says nothing; empty where neither does.
fn view_heap_word(var: impl Fn(&str) -> Option<String>) -> String {
    ["XIAOHU_VIEW_HEAP", "VICTORY_VIEW_HEAP"]
        .into_iter()
        .filter_map(|name| var(name))
        .map(|value| value.trim().to_ascii_lowercase())
        .find(|value| !value.is_empty())
        .unwrap_or_default()
}

#[cfg(test)]
#[test]
fn the_view_heaps_alias_counts_only_where_its_own_name_says_nothing() {
    for (own, alias, expected) in [
        (None, None, ""),
        (Some(" Portable "), None, "portable"),
        (None, Some("portable"), "portable"),
        (Some("  "), Some("uncapped"), "uncapped"),
        (Some("uncapped"), Some("portable"), "uncapped"),
        (Some("auto"), Some("portable"), "auto"),
    ] {
        let var = |name: &str| match name {
            "XIAOHU_VIEW_HEAP" => own.map(str::to_owned),
            "VICTORY_VIEW_HEAP" => alias.map(str::to_owned),
            other => panic!("{other}"),
        };
        assert_eq!(view_heap_word(var), expected, "{own:?} {alias:?}");
    }
}

#[cfg(test)]
#[test]
fn a_view_heap_is_capped_on_windows_amd_and_where_wine_is_asked_to() {
    assert!(view_heap_capped(false, true, false, false));
    assert!(!view_heap_capped(false, true, true, false));
    for amd in [false, true] {
        assert!(!view_heap_capped(true, amd, false, false), "as before under Wine");
        assert!(view_heap_capped(true, amd, false, true));
    }
    assert!(!view_heap_capped(false, false, false, true), "the word is Wine's alone");
}

pub(crate) fn probe_view_limit() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let Some(host) = host() else { return };
        let fits = |count: u32| -> windows::core::Result<()> {
            let _call = xiaohu_core::host_call::enter(xiaohu_core::host_call::HostCall::CreateDescriptorHeap);
            // SAFETY: plain heap creation; the heap is released at once.
            let made: windows::core::Result<ID3D12DescriptorHeap> = unsafe {
                host.device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: count,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
            };
            if let Err(error) = &made {
                let (resource_binding_tier, max_view_descriptors) = view_heap_caps(host);
                tracing::info!(
                    views = count,
                    hresult = format_args!("{:#010x}", error.code().0 as u32),
                    resource_binding_tier = ?resource_binding_tier,
                    max_view_descriptors = ?max_view_descriptors,
                    "host shader-visible descriptor heap allocation failed"
                );
            }
            made.map(drop)
        };
        let missing_wide_variants = crate::shader_replace::missing_wide_variants();
        let word = view_heap_word(|name| std::env::var(name).ok());
        let capped = view_heap_capped(crate::host::on_wine(), host.is_amd(), word == "uncapped", word == "portable");
        // The probe's HRESULT when the driver refuses the uncapped heap (why
        // a card that should hold it falls back to the portable size).
        let (views, uncapped_probe_hresult) = if !capped && missing_wide_variants == 0 {
            let (tier, max_view_descriptors) = view_heap_caps(host);
            if !wide_view_heap_fits_caps(tier, max_view_descriptors, UNCAPPED_VIEWS) {
                tracing::info!(
                    views = UNCAPPED_VIEWS,
                    resource_binding_tier = ?tier,
                    max_view_descriptors = ?max_view_descriptors,
                    "host shader-visible descriptor heap capped below wide size; skipping wide probe"
                );
                (PORTABLE_VIEWS, None)
            } else {
                match fits(UNCAPPED_VIEWS) {
                    Ok(()) => (UNCAPPED_VIEWS, None),
                    Err(error) => (PORTABLE_VIEWS, Some(error.code())),
                }
            }
        } else {
            (PORTABLE_VIEWS, None)
        };
        tracing::info!(
            views,
            missing_wide_variants,
            capped,
            uncapped_probe_hresult = ?uncapped_probe_hresult,
            "host view heaps: hold {views} views, view indices are clamped to the null slot at the end from the first \
             shader on"
        );
        xiaohu_shader::emit::set_view_heap_limit(views - 1);
        let end = title_end(views);
        tracing::debug!(
            title_slots = end,
            "descriptor tables as lists of view slots: the title's slots end at {end}, a null slot; {SINGLES} single \
             slots and {STAGED} staged views follow"
        );
        xiaohu_shader::emit::set_view_title_limit(end);
        crate::slowtrace::init();
        crate::hitch::init();
        let _ = crate::perf_flags::heap_pass_preresolve();
        crate::fence::targeted_wait();
        crate::fence::fence_settle_recheck();
        crate::pipeline::host::log_pipeline_trace_startup(host, views);
    });
}

/// The dynamic slots of a view heap: single slots a list takes for a constant view or a view that is not
/// staged, the views of the scratch chunks that hold lists, the root
/// UAVs' one-view tables and the runs of title memory's copies
/// (`crate::memory`). A list holds the slots it took until its submissions
/// have run, or it is reset or released.
const SINGLES: u32 = 1 << 17;

/// The slots of the view heap made first that hold the staged views
/// (`super::stage`), past the single slots.
const STAGED: u32 = 1 << 18;

/// The views of the host view heap: the wide one where the card holds it, else
/// the portable one ([`probe_view_limit`]).
pub(crate) const fn views_for(wide: bool) -> u32 {
    if wide { UNCAPPED_VIEWS } else { PORTABLE_VIEWS }
}

/// Where the title's slots end in a host view heap of
/// `size` slots whose last one is null. The slot there is null too, what
/// an index a shader computes into the heap past the title's reads
/// (`xiaohu_shader::emit::set_view_title_limit`); the single slots and
/// the staged views follow it.
pub(super) const fn title_end(size: u32) -> u32 {
    size.saturating_sub(2 + SINGLES + STAGED)
}

/// The title slot limit on a 1,000,000-view portable host heap (`606,782`).
const PORTABLE_TITLE_LIMIT: u32 = title_end(PORTABLE_VIEWS);

/// Cheap, always-on counters for title view writes into shader-visible view heaps,
/// logged once a minute at INFO to measure whether the title uses high view slots.
static TITLE_VIEW_WRITES_MIN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static TITLE_VIEW_WRITES_PAST_HOST_MIN: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
static TITLE_VIEW_WRITES_PAST_PORTABLE_MIN: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
static TITLE_VIEW_HIGHEST_MIN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static TITLE_VIEW_HIGHEST_EVER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static TITLE_VIEW_LOG_EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
static TITLE_VIEW_LAST_LOG_SECS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

fn record_title_view_write(index: u32, host_count: u32) {
    use std::sync::atomic::Ordering::Relaxed;
    if crate::perf_flags::fast_view_copy() == crate::perf_flags::SwitchMode::On {
        struct Local {
            writes: u64,
            past_host: u64,
            past_portable: u64,
            highest: u32,
        }
        thread_local! {
            static LOCAL: std::cell::RefCell<Local> = const {
                std::cell::RefCell::new(Local { writes: 0, past_host: 0, past_portable: 0, highest: 0 })
            };
        }
        let flush = LOCAL.with_borrow_mut(|l| {
            l.writes += 1;
            if index >= host_count {
                l.past_host += 1;
            }
            if index >= PORTABLE_TITLE_LIMIT {
                l.past_portable += 1;
            }
            if index > l.highest {
                l.highest = index;
            }
            if l.writes < 64 {
                None
            } else {
                let out = (l.writes, l.past_host, l.past_portable, l.highest);
                l.writes = 0;
                l.past_host = 0;
                l.past_portable = 0;
                l.highest = 0;
                Some(out)
            }
        });
        let Some((w, ph, pp, hi)) = flush else {
            return;
        };
        let writes = TITLE_VIEW_WRITES_MIN.fetch_add(w, Relaxed) + w;
        if ph > 0 {
            TITLE_VIEW_WRITES_PAST_HOST_MIN.fetch_add(ph, Relaxed);
        }
        if pp > 0 {
            TITLE_VIEW_WRITES_PAST_PORTABLE_MIN.fetch_add(pp, Relaxed);
        }
        TITLE_VIEW_HIGHEST_MIN.fetch_max(hi, Relaxed);
        TITLE_VIEW_HIGHEST_EVER.fetch_max(hi, Relaxed);
        if writes & 0xFC0 != 0 {
            return;
        }
    } else {
        let writes = TITLE_VIEW_WRITES_MIN.fetch_add(1, Relaxed) + 1;
        if index >= host_count {
            TITLE_VIEW_WRITES_PAST_HOST_MIN.fetch_add(1, Relaxed);
        }
        if index >= PORTABLE_TITLE_LIMIT {
            TITLE_VIEW_WRITES_PAST_PORTABLE_MIN.fetch_add(1, Relaxed);
        }
        TITLE_VIEW_HIGHEST_MIN.fetch_max(index, Relaxed);
        TITLE_VIEW_HIGHEST_EVER.fetch_max(index, Relaxed);
        if writes & 0xFF != 0 {
            return;
        }
    }
    let elapsed = TITLE_VIEW_LOG_EPOCH
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_secs();
    let last = TITLE_VIEW_LAST_LOG_SECS.load(Relaxed);
    if elapsed < last.saturating_add(60) {
        return;
    }
    if TITLE_VIEW_LAST_LOG_SECS
        .compare_exchange(last, elapsed, Relaxed, Relaxed)
        .is_err()
    {
        return;
    }
    let total = TITLE_VIEW_WRITES_MIN.swap(0, Relaxed);
    let past_host_limit = TITLE_VIEW_WRITES_PAST_HOST_MIN.swap(0, Relaxed);
    let past_portable_limit = TITLE_VIEW_WRITES_PAST_PORTABLE_MIN.swap(0, Relaxed);
    let highest_slot = TITLE_VIEW_HIGHEST_MIN.swap(0, Relaxed);
    let highest_ever = TITLE_VIEW_HIGHEST_EVER.load(Relaxed);
    let host_title_limit = xiaohu_shader::emit::view_title_limit();
    tracing::info!(
        writes = total,
        past_host_limit,
        past_portable_limit,
        highest_slot,
        highest_ever,
        host_title_limit,
        portable_title_limit = PORTABLE_TITLE_LIMIT,
        "host view heap: title view writes in last minute"
    );
}

/// Diagnostics: the highest title slot a device call wrote (plus one; 0:
/// none), and the writes at or past the host's title slots.
#[cfg(feature = "diagnostics")]
pub(crate) static DEVICE_WRITES: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The most samplers a host sampler heap takes, and what shaders clamp a
/// computed sampler index to.
const SAMPLERS: u32 = 2048;

impl HostHeap {
    pub(crate) fn new(sampler: bool, count: u32) -> Option<Self> {
        let host = host()?;
        let kind = if sampler {
            D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER
        } else {
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV
        };
        let make = |count: u32| -> windows::core::Result<ID3D12DescriptorHeap> {
            // (A view heap's memory is in no pool of the account: the
            // system's figures around its making say what it takes.)
            if !sampler {
                host.log_video_memory(&format!("right before a view heap of {count} is made"));
            }
            let _call = xiaohu_core::host_call::enter(xiaohu_core::host_call::HostCall::CreateDescriptorHeap);
            // SAFETY: plain heap creation.
            let heap = unsafe {
                host.device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: kind,
                        NumDescriptors: count,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
            };
            if !sampler {
                host.log_video_memory("right after that view heap is made");
            }
            heap
        };
        // A view heap: a null slot, the single slots and the staged views
        // past the title's.
        let extra = if sampler { 0 } else { 1 + SINGLES + STAGED };
        // A view heap ends at the null slot shaders clamp view indices to
        // (`probe_view_limit`), whatever the title's own count: the title's
        // slots, then the lists' ones, then null up to and with that slot.
        if !sampler {
            probe_view_limit();
            prewarm_neutral_stand_ins(&host.device);
        }
        let null = if sampler {
            0
        } else {
            xiaohu_shader::emit::view_heap_limit()
        };
        let defer_padding = sampler && count < SAMPLERS && crate::perf_flags::defer_sampler_padding();
        let fill_padding = |heap: &ID3D12DescriptorHeap, size: u32| {
            // SAFETY: a live heap; slots inside it.
            unsafe {
                let start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
                let step = host.device.GetDescriptorHandleIncrementSize(kind) as usize;
                let plain = D3D12_SAMPLER_DESC {
                    Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
                    AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                    AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                    AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                    MaxLOD: f32::MAX,
                    MaxAnisotropy: 1,
                    ..Default::default()
                };
                for i in count..size {
                    host.device.CreateSampler(
                        &plain,
                        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start + i as usize * step },
                    );
                }
            }
        };
        let (heap, count, size) = if sampler {
            // A sampler heap of the most a host takes, whatever the title's
            // count: shaders that pick a sampler by an index they compute
            // clamp it to 2,047 (`xiaohu_shader::emit::Shader::heap_handle`),
            // and an index past a smaller heap read what the host had after
            // it. Under vkd3d-proton that stopped the card (an MMU fault in
            // the draw of PS_DecorationBlend, whose title heap has 128
            // samplers; its breadcrumbs named the draw). The slots past the
            // title's hold a plain sampler.
            let size = count.max(SAMPLERS);
            match make(size) {
                Ok(heap) => {
                    if !defer_padding {
                        fill_padding(&heap, size);
                    }
                    (heap, count, size)
                }
                Err(e) => {
                    tracing::warn!(error = %e, count, sampler, "host descriptor heap: not made");
                    return None;
                }
            }
        } else if null == 0 {
            match make(count + extra) {
                Ok(heap) => (heap, count, count + extra),
                Err(e) => {
                    tracing::warn!(error = %e, count, sampler, "host descriptor heap: not made");
                    return None;
                }
            }
        } else {
            let size = null + 1;
            // The title's slots end where the translator was told.
            let end = title_end(size);
            if count > end {
                tracing::info!(count, end, "host view heap: title slots past {end} read a null slot");
            }
            let fitted = count.min(end);
            match make(size) {
                Ok(heap) => (heap, fitted, size),
                Err(e) => {
                    tracing::warn!(error = %e, count, size, "host view heap: not made");
                    return None;
                }
            }
        };
        // SAFETY: a live heap.
        let (cpu, step) = unsafe {
            (
                heap.GetCPUDescriptorHandleForHeapStart().ptr,
                host.device.GetDescriptorHandleIncrementSize(kind),
            )
        };
        tracing::debug!(count, sampler, "host descriptor heap: made");
        // SAFETY: a live shader-visible heap.
        let gpu = unsafe { heap.GetGPUDescriptorHandleForHeapStart().ptr };
        let table = |what: &'static str| {
            (!sampler)
                .then(|| {
                    let bytes = u64::from(xiaohu_shader::emit::SLOT_STRIDES_COUNT) * 4;
                    // Read by shaders, only written by the CPU: in the card's
                    // memory, as the lists' scratch memory.
                    let made = host.card_mapped_buffer(crate::hostmem::Pool::Bind, bytes);
                    let (buffer, data) = match made {
                        Some(made) => made,
                        None => host.upload_buffer(crate::hostmem::Pool::Bind, bytes)?,
                    };
                    // SAFETY: the buffer's whole mapping; a live buffer.
                    let gpu = unsafe {
                        std::ptr::write_bytes(data, 0, bytes as usize);
                        buffer.GetGPUVirtualAddress()
                    };
                    crate::host::name(&buffer, || what.to_owned());
                    Some((buffer, gpu, data as usize))
                })
                .flatten()
        };
        let joined_asked = !sampler && xiaohu_shader::emit::shift_words_asked();
        let joined = joined_asked
            .then(|| table("element strides and raw view shifts by view heap slot"))
            .flatten()
            .map(|(buffer, gpu, data)| (gpu, std::sync::Arc::new(Joined::new(buffer, data as *mut u32))));
        let strides = table("element strides by view heap slot").map(|(buffer, gpu, data)| {
            let mut strides = Strides::new(buffer, data as *mut u32, count);
            strides.joined = joined.as_ref().map(|j| j.1.clone());
            (gpu, std::sync::Arc::new(strides))
        });
        let shifts = table("raw view shifts by view heap slot").map(|(buffer, gpu, data)| {
            let mut shifts = Shifts::new(buffer, data as *mut u32);
            shifts.joined = joined.as_ref().map(|j| j.1.clone());
            (gpu, std::sync::Arc::new(shifts))
        });
        if joined_asked && !joined_whole([joined.is_some(), strides.is_some(), shifts.is_some()]) {
            tracing::warn!(
                count,
                "host view heap: not made, no memory for its tables of strides and shifts (XIAOHU_SHIFT_WORDS)"
            );
            return None;
        }
        // A view heap: [0, count) the title's, `title_null` null, the single
        // slots, the staged views, null to the end.
        let (dynamic, dynamic_base) = if sampler {
            (0, count)
        } else {
            let end = if null == 0 { count } else { title_end(size) };
            (SINGLES, end + 1)
        };
        let slots_end = if sampler { count } else { dynamic_base + SINGLES + STAGED };
        if !sampler && table_atomics() && slots_end > xiaohu_shader::emit::SLOT_STRIDES_COUNT {
            tracing::warn!(
                slots_end,
                table = xiaohu_shader::emit::SLOT_STRIDES_COUNT,
                "host view heap: its slots go past the table of strides; atomics through tables' views in \
                 the slots past it stay raw (XIAOHU_TABLE_ATOMICS)"
            );
        }
        // The dynamic slots that are never handed out.
        let fixed = if cfg!(feature = "diagnostics") && xiaohu_shader::emit::loop_report() { 2 } else { 1 };
        let mode = std::env::var("XIAOHU_DESCRIPTOR_STRIPES")
            .or_else(|_| std::env::var("VICTORY_DESCRIPTOR_STRIPES"))
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0);
        let stripes = Stripes::new(count as usize, mode);
        let h = HostHeap {
            heap,
            cpu,
            gpu,
            step,
            count,
            dynamic,
            dynamic_base,
            sampler,
            heap_view_range: HeapViewRange::default(),
            heap_view_tried: Mutex::new(false),
            made_locks: (0..stripes.len()).map(|_| MadeStripe(Mutex::default())).collect(),
            preresolve_closed: AtomicBool::new(false),
            preresolve_sync_pending: AtomicBool::new(!sampler),
            ahead_slot: AheadSlot::new(),
            stripes,
            made: (0..count as usize)
                .map(|_| std::sync::atomic::AtomicU64::new(0))
                .collect(),
            null_kind: (0..count as usize)
                .map(|_| std::sync::atomic::AtomicU8::new(if sampler { NULL_KIND_OTHER } else { NULL_KIND_DEFAULT_SRV }))
                .collect(),
            kept: Arc::new((0..slots_end).map(|_| Mutex::new(None)).collect()),
            pool_slots: PoolSlots::new(count, !sampler && crate::perf_flags::pool_slot_marks()),
            buffer_users: Arc::default(),
            dynamic_kept_bits: (0..(dynamic as usize).div_ceil(64))
                .map(|_| std::sync::atomic::AtomicU64::new(0))
                .collect(),
            // (A view heap's first dynamic slot is the heap view's for good:
            // `HostHeap::heap_view`; with the loop report its second is
            // the report's, `crate::loopreport`.)
            next: Mutex::new((0, (0..dynamic).map(|at| at < fixed).collect())),
            free: std::sync::atomic::AtomicU32::new(dynamic.saturating_sub(fixed)),
            too_long: std::sync::atomic::AtomicU32::new(u32::MAX),
            strides,
            shifts,
            joined,
            buffers: Mutex::default(),
            full_reader: Mutex::default(),
            is_buffer: (0..(count as usize).div_ceil(64))
                .map(|_| std::sync::atomic::AtomicU64::new(0))
                .collect(),
            buffer_held: (0..if sampler { 0 } else { (count as usize).div_ceil(64) })
                .map(|_| std::sync::atomic::AtomicU64::new(0))
                .collect(),
            changed: Mutex::new(PendingBufferSlots { slots: BufferChanges::new(count, !sampler && crate::perf_flags::heap_pass_slot_bitmap()), sources: [0; 5] }),
            trace_pass_sources: crate::perf_flags::heap_pass_sources(),
            has_changed: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "diagnostics")]
            null_why: (0..if sampler { 0 } else { slots_end })
                .map(|_| std::sync::atomic::AtomicU8::new(0))
                .collect(),
            last_real_frame: (!sampler && crate::texevents::flicker_log_on()).then(|| {
                (0..count)
                    .map(|_| std::sync::atomic::AtomicU32::new(0))
                    .collect()
            }),
        };
        // A slot never written is undefined: shaders reading one (a slot
        // the title wrote in a way we do not know, or a table entry no
        // used-resource entry names) read a wild address. Every title slot
        // starts null instead (for sampler heaps, leave the linear fallback
        // slots in `count..size` intact).
        let started = std::time::Instant::now();
        // (With XIAOHU_DEFER_SAMPLER_PADDING the padding was not written, so
        // the whole heap is filled as before.)
        let fill = null_fill_count(sampler && !defer_padding, count, size);
        if let Err(e) = h.fill_null(kind, fill) {
            tracing::warn!(error = %e, "host descriptor heap: its slots not made null; retrying heap creation");
            return None;
        }
        // Register GPU_RANGES only after null-fill succeeds so a retried heap
        // never leaves duplicate stale ranges behind.
        GPU_RANGES.lock().unwrap_or_else(|e| e.into_inner()).push((
            gpu,
            u64::from(size) * u64::from(step),
            u64::from(step),
            sampler,
        ));
        tracing::debug!(ms = started.elapsed().as_millis(), "host descriptor heap: its slots made null");
        if !sampler {
            let shifts = h.shifts.as_ref().map(|s| s.1.clone());
            let strides = h.strides.as_ref().map(|s| s.1.clone());
            super::stage::use_region(&h.heap, h.cpu, h.step, dynamic_base + SINGLES, STAGED, shifts, strides);
            #[cfg(feature = "diagnostics")]
            crate::shows::heap(h.cpu, h.step, [dynamic_base, dynamic_base + SINGLES, slots_end]);
            #[cfg(feature = "diagnostics")]
            crate::loopreport::show(&h, dynamic_base);
        }
        Some(h)
    }

    /// Makes the first `total` slots null: one null slot in a CPU-side heap,
    /// doubled by copies to a block, the block copied over the heap.
    fn fill_null(&self, kind: D3D12_DESCRIPTOR_HEAP_TYPE, total: u32) -> windows::core::Result<()> {
        let block_size = null_fill_block_size(total);
        if block_size == 0 {
            return Ok(());
        }
        let Some(host) = host() else { return Ok(()) };
        // SAFETY: plain heap creation and copies inside live heaps.
        unsafe {
            let block: ID3D12DescriptorHeap =
                host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: block_size,
                    ..Default::default()
                })?;
            let start = block.GetCPUDescriptorHandleForHeapStart();
            let at = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: start.ptr + (i * self.step) as usize,
            };
            if self.sampler {
                null_sampler(start);
            } else {
                null_view(start);
            }
            let mut filled = 1;
            while filled < block_size {
                let n = filled.min(block_size - filled);
                host.device.CopyDescriptorsSimple(n, at(filled), start, kind);
                filled += n;
            }
            let mut done = 0;
            while done < total {
                let n = block_size.min(total - done);
                host.device.CopyDescriptorsSimple(n, self.cpu(done), start, kind);
                done += n;
            }
        }
        Ok(())
    }

    /// A plain point sampler at slot `index`, for sampler slots without a
    /// view.
    fn null_sampler(&self, index: u32) {
        null_sampler(self.cpu(index));
    }
}

/// Number of initial slots `fill_null` makes null: a view heap's every slot;
/// a sampler heap's title slots only, as `count..size` already holds the
/// linear fallback samplers written when the heap is made.
#[inline]
fn null_fill_count(sampler: bool, count: u32, size: u32) -> u32 {
    if sampler { count } else { size }
}

/// Staging block size for `fill_null`: at most 64K descriptors, and no more
/// than the slots filled (a 2,048-slot sampler heap gets a 2,048-slot block,
/// not a 64K one).
#[inline]
fn null_fill_block_size(total: u32) -> u32 {
    total.min(1 << 16)
}

/// A plain point sampler at `at`.
fn null_sampler(at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let Some(host) = host() else { return };
    let desc = D3D12_SAMPLER_DESC {
        Filter: D3D12_FILTER_MIN_MAG_MIP_POINT,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        MaxAnisotropy: 1,
        ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
        ..Default::default()
    };
    // SAFETY: a slot of a sampler heap of ours.
    unsafe { host.device.CreateSampler(&desc, at) };
}

/// Diagnostics: what recording a draw's table entries costs, per frame
/// ([`drawstat::line`]). Counted on the recording thread with no shared
/// write (a thread's counts join the totals every 256 binds,
/// [`drawstat::flush`]: a list's tables are given back on another thread);
/// times are processor ticks, two reads a span, so that the counting does
/// not show in the frame time.
#[cfg(feature = "diagnostics")]
pub(crate) mod drawstat {
    use std::cell::Cell;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    /// Binds of a stage's tables (one per stage of a draw or dispatch),
    /// and ticks in them.
    pub(crate) const TABLES: usize = 0;
    pub(crate) const TABLES_T: usize = 1;
    /// Entries looked at in the title's own slots (`HostHeap::mirror` for
    /// a draw), those made anew, buffer views among them, ticks making.
    pub(crate) const LOOKED: usize = 2;
    pub(crate) const MADE: usize = 3;
    pub(crate) const MADE_BUFFERS: usize = 4;
    pub(crate) const MADE_T: usize = 5;
    /// Times the heap's lock was held by another thread, ticks blocked.
    pub(crate) const LOCK_WAITS: usize = 6;
    pub(crate) const LOCK_T: usize = 7;
    /// Asks that a view's memory be readable (`crate::draw`, `readable`),
    /// ticks.
    pub(crate) const READABLE: usize = 8;
    pub(crate) const READABLE_T: usize = 9;
    /// The asks by what they found: a buffer view of a copy whose card
    /// buffer is the layer's (its copy held, nothing else), a buffer view
    /// with a refresh step recorded, a buffer view with no host copy, a
    /// texture view, an unordered texture view, or another view that reaches
    /// the end of readable without a more specific classification (14 unused).
    pub(crate) const BUFFER_OWNED: usize = 10;
    pub(crate) const BUFFER_REFRESH: usize = 11;
    pub(crate) const BUFFER_NONE: usize = 12;
    pub(crate) const TEXTURE: usize = 13;
    pub(crate) const TEXTURE_UNORDERED: usize = 15;
    pub(crate) const OTHER: usize = 16;
    /// Calls to `readable` that return early for a view of nothing.
    pub(crate) const READABLE_EMPTY: usize = 77;
    /// Finds made for root shader resource views (with [`FINDS`]).
    pub(crate) const FIND_ROOT_SRV: usize = 17;
    /// Dynamic slots taken by the one-view tables of root UAVs.
    pub(crate) const SLOTS_ROOT_UAVS: usize = 18;
    /// Stage binds through lists (`crate::draw`, `table_lists`) and their
    /// ticks; binds of stages that name table entries and read none through
    /// lists; binds dropped (a table nothing described, no scratch memory,
    /// no single slot).
    pub(crate) const LIST_BINDS: usize = 19;
    pub(crate) const LIST_T: usize = 20;
    pub(crate) const LIST_NONE: usize = 21;
    pub(crate) const LIST_DROPPED: usize = 22;
    /// View tables bound at those binds.
    pub(crate) const LIST_TABLES: usize = 23;
    /// Entries built or walked again: a staged view's slot, a constant
    /// view's place, another single slot, the null slot; and the staged
    /// views of a view heap without the staged region (made at a single
    /// slot).
    pub(crate) const LIST_STAGED: usize = 24;
    pub(crate) const LIST_CONSTANT: usize = 25;
    pub(crate) const LIST_SINGLE: usize = 26;
    pub(crate) const LIST_NULL: usize = 27;
    pub(crate) const LIST_ELSEWHERE: usize = 28;
    /// Single slots taken.
    pub(crate) const LIST_SINGLES: usize = 29;
    /// Host copies the bind path asked for by address (`crate::draw`'s
    /// `Asker`): finds made, [`FIND_KINDS`] kinds from
    /// here (a vertex buffer, an index buffer, a root constant view, a root
    /// view's bias, a table's constant view, indirect arguments or count, a
    /// table's buffer view resolved again: one or two finds; a buffer view
    /// staged: its making's find).
    pub(crate) const FINDS: usize = 30;
    pub(crate) const FIND_KINDS: usize = 8;
    /// Answers taken from a staged view's resolved copy, and from a draw
    /// state's memo, in place of a find; and asks for bytes of the fed
    /// heap, answered with its one copy ([`RESOLVED_FED`]).
    pub(crate) const RESOLVED_STAGED: usize = 38;
    pub(crate) const RESOLVED_MEMO: usize = 39;
    /// The check: those answers compared with a find,
    /// and those different: with no change told since the answer's stamp
    /// that could account for it (a staged view's: none met its range; a
    /// memo's: none at all), and after one.
    pub(crate) const CHECK_COMPARED: usize = 40;
    pub(crate) const CHECK_DIFFERENT: usize = 41;
    pub(crate) const CHECK_DIFFERENT_TOLD: usize = 42;
    /// Texture reads (`crate::draw`'s `readable`) whose host side was found
    /// (asked once, or kept by their staged view); the check:
    /// staged views' kept textures (`super::TextureUse`) compared with what
    /// a use finds now, and those different; draws whose targets were noted
    /// as used, and those that skipped the note (the list's last uses
    /// unchanged); the check: textures of skipped notes
    /// looked up in the list's last uses, and those last used otherwise.
    /// Asks of `readable` answered by a staged view's kept texture, of any
    /// kind ([`TEXTURE_KEPT`]).
    pub(crate) const TEXTURE_RESOLVED: usize = 43;
    pub(crate) const TEXTURE_CHECK_COMPARED: usize = 44;
    pub(crate) const TEXTURE_CHECK_DIFFERENT: usize = 45;
    pub(crate) const TARGETS_NOTED: usize = 46;
    pub(crate) const TARGETS_SKIPPED: usize = 47;
    pub(crate) const TARGETS_COMPARED: usize = 48;
    pub(crate) const TARGETS_DIFFERENT: usize = 49;
    /// Views at a bind (`crate::draw`'s `list_entry`, `Seen`; 50 to 52
    /// unused): refresh steps asked by `readable`; host copies held by a
    /// list (`HostList::hold_copy`,
    /// every asker), first and again; the check: entries
    /// named with no more work checked, and those whose refresh, copy hold
    /// or open-lock note the list does not have.
    pub(crate) const REFRESHES: usize = 53;
    pub(crate) const COPIES_HELD: usize = 54;
    pub(crate) const COPIES_HELD_AGAIN: usize = 55;
    pub(crate) const REPEAT_COMPARED: usize = 56;
    pub(crate) const REPEAT_DIFFERENT: usize = 57;
    /// Staged entries by `crate::draw`'s `Sight`: answered by the kept
    /// views' table, by a carried slot, by the fallback, made now; first
    /// and later sights in a list.
    pub(crate) const SIGHTS: usize = 58;
    /// Tables' constant views (`crate::draw`'s `table_constants`): of those
    /// read in the heap view by offset, the ones not on 256 bytes; those in
    /// the fed heap that the heap view does not show (or off 16 bytes) and
    /// that are not bound in its card buffer; filled into
    /// the list's scratch memory at submission; raw views made at a single
    /// slot (every one not read in the heap view).
    pub(crate) const CONSTANTS_OFF_256: usize = 64;
    pub(crate) const CONSTANTS_NOT_VIEWED: usize = 65;
    pub(crate) const CONSTANTS_FILLED: usize = 66;
    pub(crate) const CONSTANTS_MADE: usize = 67;
    /// Tables' entries built whose record and the kind the layout names them
    /// as do not agree on constants: named as constants with another view's
    /// record (the stage reads that view's slot as a raw view of constants);
    /// a constant view's record in the heap view named as another kind (the
    /// stage reads the null slot).
    pub(crate) const CONSTANTS_OTHER_RECORD: usize = 68;
    pub(crate) const CONSTANTS_OTHER_KIND: usize = 69;
    /// Tables' constant views with no address or no bytes (the title's
    /// null constant view), read through a raw view that reads zeros.
    pub(crate) const CONSTANTS_NULL: usize = 70;
    /// `crate::draw`'s `readable` asked for a buffer view of a copy whose
    /// card buffer is the layer's (a table's entry once per list and view,
    /// standing while the list does; an unordered view whose writes are
    /// declared, and a view outside a list, at every use): with the list's
    /// hold of the copy new, and held already; of them, reads of a buffer
    /// object's copy (a table's entry asked again after a write lock on an
    /// object opens). Unordered views through a copy whose shader writes do
    /// not stay (asked at every use), of any copy.
    pub(crate) const OWNED_FIRST: usize = 71;
    pub(crate) const OWNED_AGAIN: usize = 72;
    pub(crate) const OWNED_OBJECT: usize = 73;
    pub(crate) const UNORDERED_DECLARED: usize = 74;
    pub(crate) const RESOLVED_FED: usize = 75;
    pub(crate) const TEXTURE_KEPT: usize = 76;
    pub(super) const REBIND_QUEUED: usize = 78;
    pub(super) const REBIND_DRAINED: usize = 79;
    pub(super) const REBIND_REFUSED: usize = 80;
    pub(super) const SWAP_REPLAYED: usize = 81;
    pub(crate) const DIRECT_HITS: usize = 82;
    pub(crate) const DIRECT_MISSES: usize = 83;
    pub(crate) const SAMPLER_SKIPS: usize = 84;
    pub(crate) const PLACED_READY: usize = 85;
    /// Eligible owned SRV hits, followed by misses.
    pub(crate) const OWNED_SRV: usize = PLACED_READY + 1;
    /// Eligible texture SRV hits, followed by misses.
    pub(crate) const TEXTURE_SRV: usize = OWNED_SRV + 2;
    /// Direct misses whose completed use could be retained.
    pub(crate) const DIRECT_STORED: usize = TEXTURE_SRV + 2;
    const N: usize = DIRECT_STORED + 1;

    /// The bucket for a call to `readable`: empty views return before any
    /// other classification; otherwise keep the classification found.
    pub(crate) const fn readable_bucket(found: usize, empty: bool) -> usize {
        if empty { READABLE_EMPTY } else { found }
    }

    static TOTAL: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];
    /// The fewest dynamic slots free after some were taken (`u64::MAX`:
    /// none taken), since the last report.
    static FEWEST_FREE: AtomicU64 = AtomicU64::new(u64::MAX);
    thread_local! {
        static LOCAL: [Cell<u64>; N] = const { [const { Cell::new(0) }; N] };
    }
    /// A moment to measure ticks against.
    static BASE: std::sync::OnceLock<(std::time::Instant, u64)> = std::sync::OnceLock::new();

    /// The processor's tick count.
    pub(crate) fn ticks() -> u64 {
        // SAFETY: reads the time stamp counter.
        #[allow(unused_unsafe)]
        unsafe {
            core::arch::x86_64::_rdtsc()
        }
    }

    pub(crate) fn add(what: usize, n: u64) {
        LOCAL.with(|l| l[what].set(l[what].get() + n));
    }

    /// `free` dynamic slots are left after some were taken.
    pub(crate) fn free_left(free: u32) {
        FEWEST_FREE.fetch_min(u64::from(free), Relaxed);
    }

    /// A span of the thread's time: counted once and its ticks added when
    /// dropped.
    pub(crate) struct Span(usize, usize, u64);

    pub(crate) fn span(count: usize, time: usize) -> Span {
        Span(count, time, ticks())
    }

    impl Drop for Span {
        fn drop(&mut self) {
            let t = ticks().wrapping_sub(self.2);
            add(self.0, 1);
            add(self.1, t);
            if self.0 == TABLES && LOCAL.with(|l| l[TABLES].get()) >= 256 {
                flush();
            }
        }
    }

    /// The thread's counts into the totals.
    pub(crate) fn flush() {
        BASE.get_or_init(|| (std::time::Instant::now(), ticks()));
        LOCAL.with(|l| {
            for (cell, total) in l.iter().zip(&TOTAL) {
                let n = cell.replace(0);
                if n != 0 {
                    total.fetch_add(n, Relaxed);
                }
            }
        });
    }

    /// The lines, per frame.
    pub(crate) fn line(frames: f64) {
        let v: Vec<f64> = TOTAL.iter().map(|c| c.swap(0, Relaxed) as f64 / frames).collect();
        // Milliseconds per tick, from the ticks since the first flush.
        let per_tick = BASE.get().map_or(0.0, |(at, t)| {
            let ticks = ticks().wrapping_sub(*t).max(1) as f64;
            at.elapsed().as_secs_f64() * 1e3 / ticks
        });
        let ms = |i: usize| v[i] * per_tick;
        tracing::debug!(
            "  views for draws per frame, all recording threads: {:.0} binds' tables {:.1} ms; {:.0} entries looked at in the title's slots, {:.0} of them made anew ({:.0} buffer views, {:.1} ms), {:.0} waits for the heap's lock {:.1} ms; {:.0} asks that a view's memory be readable {:.1} ms: buffer views of memory the layer owns {:.0}, with a refresh step {:.0}, with no host copy {:.0}, texture views {:.0}, unordered texture views {:.0}, others {:.0}, empty views {:.0}",
            v[TABLES],
            ms(TABLES_T),
            v[LOOKED],
            v[MADE],
            v[MADE_BUFFERS],
            ms(MADE_T),
            v[LOCK_WAITS],
            ms(LOCK_T),
            v[READABLE],
            ms(READABLE_T),
            v[BUFFER_OWNED],
            v[BUFFER_REFRESH],
            v[BUFFER_NONE],
            v[TEXTURE],
            v[TEXTURE_UNORDERED],
            v[OTHER],
            v[READABLE_EMPTY],
        );
        tracing::debug!(
            "  readable per frame: direct hits {:.0}, misses {:.0}, sampler skips {:.0}, staged placed reads marked ready {:.0}, staged owned SRV hits {:.0}, misses {:.0}, staged texture SRV hits {:.0}, misses {:.0}, direct stored {:.0}",
            v[DIRECT_HITS],
            v[DIRECT_MISSES],
            v[SAMPLER_SKIPS],
            v[PLACED_READY],
            v[OWNED_SRV],
            v[OWNED_SRV + 1],
            v[TEXTURE_SRV],
            v[TEXTURE_SRV + 1],
            v[DIRECT_STORED],
        );
        tracing::debug!(
            "  texture reads on the bind path per frame: {:.0} with their host side found; {:.0} asks answered by a \
             staged view's kept texture; check: {:.0} kept textures \
             compared with what a use finds now, {:.1} different; targets noted as used at {:.0} draws, not at {:.0} \
             (their list's last uses unchanged); check: {:.0} compared, {:.1} different",
            v[TEXTURE_RESOLVED],
            v[TEXTURE_KEPT],
            v[TEXTURE_CHECK_COMPARED],
            v[TEXTURE_CHECK_DIFFERENT],
            v[TARGETS_NOTED],
            v[TARGETS_SKIPPED],
            v[TARGETS_COMPARED],
            v[TARGETS_DIFFERENT],
        );
        let fewest = match FEWEST_FREE.swap(u64::MAX, Relaxed) {
            u64::MAX => "none were taken".to_owned(),
            free => format!("the fewest free were {free}"),
        };
        tracing::debug!(
            "  dynamic slots taken per frame: {:.0} by the one-view tables of root UAVs; since the last report {fewest}",
            v[SLOTS_ROOT_UAVS],
        );
        tracing::debug!(
            "  descriptor tables as lists of view slots per frame: {:.0} stage binds through lists {:.1} ms, {:.0} binds of \
             stages that name table entries and read none through lists, {:.0} binds dropped (a table nothing described, \
             no scratch memory or single slot); {:.0} view tables bound at them; entries built or walked again: {:.0} \
             staged views, {:.0} constant views, {:.0} other single slots, {:.0} null ({:.0} staged views of a view heap \
             without the staged region); {:.0} single slots taken",
            v[LIST_BINDS],
            ms(LIST_T),
            v[LIST_NONE],
            v[LIST_DROPPED],
            v[LIST_TABLES],
            v[LIST_STAGED],
            v[LIST_CONSTANT],
            v[LIST_SINGLE],
            v[LIST_NULL],
            v[LIST_ELSEWHERE],
            v[LIST_SINGLES],
        );
        crate::tablefill::line(frames);
        tracing::debug!(
            "  tables' constant views per frame: {:.0} entries built or walked again; {:.0} with no address or no bytes, read as zeros; \
             {:.0} read by a raw view made at a single slot ({:.0} of them filled into scratch memory at submission, the \
             rest read in a copy on the card), the others in the heap view by offset, {:.0} of those not on 256 bytes; \
             {:.0} in the fed heap that the heap view does not show or off 16 bytes; entries named as constants with \
             another view's record {:.1}, constant views in the heap view named as another kind {:.1}",
            v[LIST_CONSTANT],
            v[CONSTANTS_NULL],
            v[CONSTANTS_MADE],
            v[CONSTANTS_FILLED],
            v[CONSTANTS_OFF_256],
            v[CONSTANTS_NOT_VIEWED],
            v[CONSTANTS_OTHER_RECORD],
            v[CONSTANTS_OTHER_KIND],
        );
        let finds = &v[FINDS..FINDS + FIND_KINDS];
        tracing::debug!(
            "  host copies by address on the bind path per frame: {:.0} answered by a staged view's resolved copy, {:.0} by \
             a draw state's memo, {:.0} by the fed heap's one copy; {:.0} asked of the copies' table (vertex buffers {:.0}, index \
             buffers {:.0}, root constant views {:.0}, root shader resource views {:.0}, root view biases {:.0}, tables' \
             constant views {:.0}, indirect \
             arguments and counts {:.0}, tables' buffer views resolved again {:.0} and buffer views staged {:.0}, one to \
             three finds each); check: {:.0} compared, {:.1} different with no change told \
             since the answer's stamp that meets it, {:.1} different after such a change",
            v[RESOLVED_STAGED],
            v[RESOLVED_MEMO],
            v[RESOLVED_FED],
            finds.iter().sum::<f64>() + v[FIND_ROOT_SRV],
            finds[0],
            finds[1],
            finds[2],
            v[FIND_ROOT_SRV],
            finds[3],
            finds[4],
            finds[5],
            finds[6],
            finds[7],
            v[CHECK_COMPARED],
            v[CHECK_DIFFERENT],
            v[CHECK_DIFFERENT_TOLD],
        );
        let sights = &v[SIGHTS..SIGHTS + 6];
        tracing::debug!(
            "  views at a bind per frame (staged entries of tables' lists): {:.0} answered by the kept views' table, {:.0} \
             by the slot their record carried, {:.0} by the fallback (the thread's views of per-frame memory made at a \
             bind, views of placed memory kept by address), {:.0} made now; {:.0} first sights in their list, {:.0} \
             repeat sights; refresh steps asked {:.0} (asked again after the list's refreshes are emptied); asks for a \
             buffer view of \
             memory the layer owns (a table's entry once per list and view) {:.0} with the list's hold of their copy \
             new, {:.0} with it held already, {:.0} of them reads of a buffer object's copy (a table's entry again \
             after a write lock on an object opens); {:.0} unordered views through a copy whose writes do not stay \
             (asked at every use); host copies held by lists (every asker) {:.0} first, \
             {:.0} again; check: {:.0} entries named with no more work compared, {:.1} \
             whose refresh, copy hold or open-lock note the list did not have",
            sights[0],
            sights[1],
            sights[2],
            sights[3],
            sights[4],
            sights[5],
            v[REFRESHES],
            v[OWNED_FIRST],
            v[OWNED_AGAIN],
            v[OWNED_OBJECT],
            v[UNORDERED_DECLARED],
            v[COPIES_HELD],
            v[COPIES_HELD_AGAIN],
            v[REPEAT_COMPARED],
            v[REPEAT_DIFFERENT],
        );
        tracing::debug!(
            "indexed buffer rebinds per frame: {:.1} queued, {:.1} drained, {:.1} refused, {:.1} swaps replayed",
            v[REBIND_QUEUED], v[REBIND_DRAINED], v[REBIND_REFUSED], v[SWAP_REPLAYED],
        );
        let [highest, past] = super::DEVICE_WRITES.each_ref().map(|c| c.load(Relaxed));
        tracing::debug!(
            "  title slots device calls wrote, since the start: the highest {} (the host's title slots end at {}), {past} writes at or past that end",
            highest.saturating_sub(1),
            xiaohu_shader::emit::view_title_limit(),
        );
    }
}

/// The slots a search for a free run of `n` looks at, in order: from `next` to
/// the end of the ring, then from the start up to `n - 1` slots past `next`,
/// so a free run that lies across `next` is found too. From `next == 0` the
/// first part is the whole ring and there is nothing before `next` to come
/// back for.
fn search_order(len: usize, next: usize, n: usize) -> impl Iterator<Item = usize> {
    let next = next.min(len);
    let back = if next == 0 { 0 } else { (next + n - 1).min(len) };
    (next..len).chain(0..back)
}

/// The first of `n` free slots in a row in `taken` (a ring of `taken.len()`
/// slots), searched from `next` ([`search_order`]). A run does not wrap past
/// the end of the ring.
fn free_run(taken: &[bool], next: usize, n: usize) -> Option<usize> {
    let len = taken.len();
    if n == 0 || n > len {
        return None;
    }
    let (mut run, mut last) = (0, usize::MAX);
    for at in search_order(len, next, n) {
        if at != last.wrapping_add(1) {
            run = 0;
        }
        last = at;
        run = if taken[at] { 0 } else { run + 1 };
        if run == n {
            return Some(at + 1 - n);
        }
    }
    None
}

impl HostHeap {
    /// `n` consecutive free dynamic slots (view heaps only), taken until
    /// [`HostHeap::release`]: the first's index.
    pub(crate) fn dynamic(&self, n: u32) -> Option<u32> {
        let _zone = xiaohu_tracy::zone_fine!("tables: take dynamic slots");
        if self.sampler || n == 0 || n > self.dynamic {
            return None;
        }
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::DynamicAsked, 1);
        let mut guard = crate::lockzone::lock_zone!(&self.next, "wait: heap next", "hold: heap next");
        let (next, taken) = &mut *guard;
        let enough = self.free.load(std::sync::atomic::Ordering::Relaxed) >= n
            && n < self.too_long.load(std::sync::atomic::Ordering::Relaxed);
        let n = n as usize;
        // From `next` to the end, then back to `n - 1` slots past `next`: a
        // free run that lies across `next` is found too, and a run never wraps
        // past the end.
        let found = if enough { free_run(taken, *next as usize, n) } else { None };
        let Some(first) = found else {
            if enough {
                self.too_long.fetch_min(n as u32, std::sync::atomic::Ordering::Relaxed);
            }
            static REFUSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let failures = REFUSED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            if dynamic_refusal_due(failures) {
                tracing::warn!(n, failures, "dynamic descriptor slots: no free run, what asked for it is not made");
            }
            #[cfg(feature = "diagnostics")]
            {
                use crate::copystat::{C, add};
                add(C::DynamicRefused, 1);
                add(C::DynamicNs, started.elapsed().as_nanos() as u64);
            }
            return None;
        };
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::DynamicNs, started.elapsed().as_nanos() as u64);
        taken[first..first + n].fill(true);
        self.free.fetch_sub(n as u32, std::sync::atomic::Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        drawstat::free_left(self.free.load(std::sync::atomic::Ordering::Relaxed));
        *next = ((first + n) % self.dynamic as usize) as u32;
        Some(self.dynamic_base + first as u32)
    }

    /// Where the `size` bytes at title address `address` (a table's
    /// constant view's constants, a buffer view's bytes) lie in the heap
    /// view, in units of 16 bytes, if they lie in it on 16 bytes: what a
    /// list's dword names with `xiaohu_shader::emit::CONSTANTS_IN_HEAP`
    /// or `BYTES_IN_HEAP`.
    #[inline]
    pub(crate) fn heap_view(&self, address: u64, size: u32) -> Option<u32> {
        let at = self.heap_offset(address, size)?;
        at.is_multiple_of(16).then(|| (at / 16) as u32)
    }

    /// [`Self::heap_view`] of a buffer view's bytes on any 4 bytes: the bits
    /// of a list's dword under `xiaohu_shader::emit::BYTES_IN_HEAP`, its
    /// units and its place (`BYTES_PLACE`).
    #[inline]
    pub(crate) fn heap_bytes(&self, address: u64, size: u32) -> Option<u32> {
        placed_units(self.heap_offset(address, size)?)
    }

    /// The byte at which the `size` bytes at title address `address` begin
    /// in the heap view, if they lie in it.
    ///
    /// The heap view is a raw view of the title's graphics heap fed in the
    /// card's memory (`crate::heapfeed`: its card buffer, from the heap's
    /// title buffer's start), at the first dynamic slot of a view heap
    /// (`xiaohu_shader::emit::heap_view_slot`, the same number in every
    /// translated shader). It is made once, at the first ask after the card
    /// buffer is made, and never made again or let go: an offset a list
    /// names stands for the run. Memory outside it has no offset (none),
    /// nor has any memory before the card buffer is made, when the heap is
    /// not fed, or when the slot is not the one shaders know.
    #[inline]
    fn heap_offset(&self, address: u64, size: u32) -> Option<u64> {
        if crate::perf_flags::desc_heap_view_inline() {
            use std::sync::atomic::Ordering::Acquire;
            let range = &self.heap_view_range.0;
            // (The end is stored last: with it, the start is there.)
            let end = range[1].load(Acquire);
            let start = range[0].load(Acquire);
            if end != 0 {
                return (address >= start && address + u64::from(size) <= end).then(|| address - start);
            }
            if start == u64::MAX {
                return None;
            }
            return self.heap_view_init(address, size);
        }
        self.heap_offset_legacy(address, size)
    }

    #[inline(never)]
    fn heap_offset_legacy(&self, address: u64, size: u32) -> Option<u64> {
        use std::sync::atomic::Ordering::Acquire;
        let range = &self.heap_view_range.0;
        let within =
            |start: u64, end: u64| (address >= start && address + u64::from(size) <= end).then(|| address - start);
        // (The end is stored last: with it, the start is there.)
        let end = range[1].load(Acquire);
        let start = range[0].load(Acquire);
        if end != 0 {
            return within(start, end);
        }
        if start == u64::MAX {
            return None;
        }
        self.heap_view_init(address, size)
    }

    #[cold]
    #[inline(never)]
    fn heap_view_init(&self, address: u64, size: u32) -> Option<u64> {
        use std::sync::atomic::Ordering::{Acquire, Release};
        let range = &self.heap_view_range.0;
        let within =
            |start: u64, end: u64| (address >= start && address + u64::from(size) <= end).then(|| address - start);
        if self.sampler || self.dynamic == 0 {
            return None;
        }
        if self.dynamic_base != xiaohu_shader::emit::heap_view_slot() {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                tracing::warn!(
                    "heap view: none in a view heap whose first dynamic slot {} is not the slot shaders read it at ({}), \
                     its tables' constants are read through views made at each bind",
                    self.dynamic_base,
                    xiaohu_shader::emit::heap_view_slot()
                );
            });
            return None;
        }
        let mut tried = self.heap_view_tried.lock().unwrap_or_else(|e| e.into_inner());
        if *tried {
            let (end, start) = (range[1].load(Acquire), range[0].load(Acquire));
            return if end != 0 { within(start, end) } else { None };
        }
        // The heap fed in the card's memory (`crate::heapfeed`): a raw view
        // of its card buffer, from the heap's title buffer's start. Its
        // callers ask only for bytes of a fed copy, so the card buffer is
        // made; none if it is not (a later ask makes the view).
        let Some((buffer, from, len)) = crate::heapfeed::card_buffer() else {
            return None;
        };
        *tried = true;
        let len = len.min(xiaohu_shader::emit::CONSTANTS_REACH);
        if self.raw_at(self.dynamic_base, &buffer, 0, len).is_none() {
            // Pairs with the Acquire load of start above. No range was published.
            range[0].store(u64::MAX, Release);
            return None;
        }
        tracing::debug!(
            "heap view: a raw view of {from:#x}+{len:#x} of the title's graphics heap fed in the card's memory at \
             view heap slot {}; tables' constants there are read through it by offset",
            self.dynamic_base
        );
        range[0].store(from, Release);
        range[1].store(from + len, Release);
        within(from, from + len)
    }

    /// The null slot that ends the title's slots in a view heap, what a
    /// list's entry of no view names.
    pub(crate) fn title_null(&self) -> u32 {
        self.dynamic_base - 1
    }

    /// The title slots this heap has host slots for; fewer than the title's
    /// when the host caps its size.
    pub(crate) fn count(&self) -> u32 {
        self.count
    }

    /// The GPU address of the table of element strides by title slot (view
    /// heaps).
    pub(crate) fn strides_gpu(&self) -> Option<u64> {
        self.strides.as_ref().map(|s| s.0)
    }

    /// The GPU address of the table of raw view shifts by host slot (view
    /// heaps; see the field).
    pub(crate) fn shifts_gpu(&self) -> Option<u64> {
        self.shifts.as_ref().map(|s| s.0)
    }

    /// The table of raw view shifts by host slot (see the field).
    pub(crate) fn shifts_buffer(&self) -> Option<&ID3D12Resource> {
        self.shifts.as_ref().map(|s| &s.1.buffer)
    }

    /// The GPU address of the table of strides and shifts in one ([`Joined`]) and its
    /// buffer, for a list to hold.
    pub(crate) fn joined_table(&self) -> Option<(u64, &ID3D12Resource)> {
        self.joined.as_ref().map(|j| (j.0, &j.1.buffer))
    }

    /// Host slot `index` now holds a view that begins `shift` bytes before
    /// the console's view it was made from (0: any view but a raw buffer
    /// view made so; see the field). Written with the slot's descriptor,
    /// before any list that reads it is submitted.
    pub(crate) fn set_shift(&self, index: u32, shift: u32) {
        write_shift(self.shifts.as_ref().map(|s| &*s.1), index, shift);
    }

    /// Reads the recorded raw-view start shift (0, 4, 8, or 12 bytes; or
    /// `SHIFT_STRUCTURE` = 0x80 for ray-tracing structures) for host slot
    /// `index` locklessly from `Shifts::held`.
    #[inline]
    pub(crate) fn shift_of(&self, index: u32) -> u32 {
        self.shifts
            .as_ref()
            .and_then(|s| s.1.held.get(index as usize))
            .map_or(0, |a| u32::from(a.load(std::sync::atomic::Ordering::Relaxed)))
    }

    /// Monotonic counter incremented whenever [`HostHeap::set_shift`] actually
    /// changes any slot's recorded raw-view shift in place.
    #[inline]
    pub(crate) fn shift_epoch(&self) -> u64 {
        self.shifts
            .as_ref()
            .map_or(0, |s| s.1.epoch.load(std::sync::atomic::Ordering::Acquire))
    }

    /// Host slot `index` now holds a view with stride/kind word `stride_val`
    /// (`xiaohu_shader::emit::SLOT_STRIDES`), written outside the title's view writes:
    /// kept with [`table_atomics`] only ([`write_stride`]).
    pub(crate) fn set_stride(&self, index: u32, stride_val: u32) {
        write_stride(self.strides.as_ref().map(|s| &*s.1), index, stride_val);
    }

    /// The table's buffer, for a list to hold.
    pub(crate) fn strides_buffer(&self) -> Option<&ID3D12Resource> {
        self.strides.as_ref().map(|s| &s.1.buffer)
    }

    /// Makes host slot `index` (title slot `handle`) null again if it shows
    /// `texture` (a texture of `crate::texevents` whose memory the title
    /// released), at the end of its linger. True if it did.
    ///
    /// The linger's end is decided without this lock
    /// (`crate::texevents::lingered`), and a making on a recording thread
    /// may come between that and this: one that begins a hold of the slot
    /// on the released texture it shows, or makes the slot again of that
    /// texture. Made null after it, the slot would read null to every bind
    /// until the hold ends. Every making holds this lock from its read of
    /// the record to the end of its judgement, so the registry is asked
    /// again under it whether the linger is still over
    /// (`crate::texevents::linger_over`), and the slot is made null only
    /// then: the decision and the null are one step to every making.
    /// Acquires `index`'s making stripe, yielding the stripe mutex if the
    /// slot-upkeep worker currently has `index` reserved for an off-lock D3D12
    /// descriptor write ([`AheadSlot`]). Other slots sharing the same stripe
    /// never wait.
    fn lock_stripe(&self, index: u32) -> std::sync::MutexGuard<'_, Installed<Shadow>> {
        self.lock_stripe_for(index, false)
    }

    fn lock_stripe_for(&self, index: u32, for_draw: bool) -> std::sync::MutexGuard<'_, Installed<Shadow>> {
        let stripe = &self.made_locks[self.stripes.at(index)].0;
        loop {
            #[cfg(not(feature = "diagnostics"))]
            let guard = {
                let _ = for_draw;
                stripe.lock().unwrap_or_else(|e| e.into_inner())
            };
            // For a draw, the wait is timed only when another thread holds
            // the lock.
            #[cfg(feature = "diagnostics")]
            let guard = {
                let free = if for_draw {
                    drawstat::add(drawstat::LOOKED, 1);
                    stripe.try_lock().ok()
                } else {
                    None
                };
                free.unwrap_or_else(|| {
                    let _blocked = for_draw.then(|| drawstat::span(drawstat::LOCK_WAITS, drawstat::LOCK_T));
                    stripe.lock().unwrap_or_else(|e| e.into_inner())
                })
            };
            if self.ahead_slot.is_reserved(index) {
                drop(guard);
                #[cfg(feature = "diagnostics")]
                let _blocked = for_draw.then(|| drawstat::span(drawstat::LOCK_WAITS, drawstat::LOCK_T));
                self.ahead_slot.wait_not(index);
                continue;
            }
            return guard;
        }
    }

    pub(crate) fn unmake_shown(&self, index: u32, handle: u64, texture: &ID3D12Resource) -> bool {
        use windows::core::Interface;
        if index >= self.count {
            return false;
        }
        let _stripe = self.lock_stripe(index);
        let shows = self.kept.get(index as usize).is_some_and(|k| {
            crate::lockzone::lock_zone_fine!(k, "wait: heap kept", "hold: heap kept")
                .as_ref()
                .is_some_and(|kept| kept.as_raw() == texture.as_raw())
        });
        if !shows {
            return false;
        }
        if !crate::texevents::linger_over(handle) {
            #[cfg(feature = "diagnostics")]
            super::RECORDS[super::LINGER_REFUSED].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return false;
        }
        #[cfg(feature = "diagnostics")]
        {
            let [tag, i, generation] = super::read_record::<3>(handle);
            crate::texevents::nulled_naming((tag == VIEW_TAG).then(|| view_at(i, generation)).flatten().as_ref());
        }
        self.unmake(index);
        true
    }

    /// Whether title slot `index` holds a host resource for what it shows.
    pub(crate) fn keeps(&self, index: u32) -> bool {
        self.kept.get(index as usize).is_some_and(|k| k.lock().unwrap_or_else(|e| e.into_inner()).is_some())
    }

    /// Clears or remakes title descriptor slots whose `kept` resource belongs
    /// to a retired alias pool in `retired` (called only after the pool has
    /// settled for `POOL_RETIRE_FRAMES` frames and its GPU-fence token has
    /// completed in `host::bury`).
    pub(crate) fn retire_pool_slots(&self, retired: &[u64], handle_base: u64, step: u64) -> (usize, usize) {
        if self.sampler || retired.is_empty() {
            return (0, 0);
        }
        let mut nulled = 0usize;
        let mut remade = 0usize;
        for index in self.pool_slots.iter() {
            let matches_retired = self.kept.get(index as usize).is_some_and(|slot| {
                slot.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .and_then(crate::poolheap::resource_pool_id)
                    .is_some_and(|pid| retired.contains(&pid))
            });
            if !matches_retired {
                continue;
            }
            let handle = handle_base + u64::from(index) * step;
            let live_view = {
                // (Not while the slot-upkeep worker writes this slot: it does
                // so with the stripe let go, [`AheadSlot`].)
                let mut installed = self.lock_stripe(index);
                let still_retired = self.kept.get(index as usize).is_some_and(|slot| {
                    slot.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .as_ref()
                        .and_then(crate::poolheap::resource_pool_id)
                        .is_some_and(|pid| retired.contains(&pid))
                });
                if !still_retired {
                    continue;
                }
                let [tag, i, generation] = super::read_record::<3>(handle);
                let view = (tag == VIEW_TAG).then(|| view_at(i, generation)).flatten();
                if view.is_none() {
                    let prev_made = self.made[index as usize].swap(0, std::sync::atomic::Ordering::Release);
                    self.mark_slot_freed(index);
                    self.null_kind[index as usize]
                        .store(NULL_KIND_DEFAULT_SRV, std::sync::atomic::Ordering::Relaxed);
                    self.make_null(index);
                    // The copy the slot showed as a buffer goes with it: held on,
                    // it would keep the pool's heap until the title writes the
                    // slot again.
                    self.buffer_users.publish(&mut installed, index, None, None, None);
                    self.note_buffer(index, None, By::Drain, prev_made);
                    crate::texevents::not_shown(handle);
                    nulled += 1;
                    false
                } else {
                    // Invalidate `made` with `REMADE_AWAY` (non-zero, never a valid key)
                    // before releasing the stripe lock so lock-free `can_skip_same_write`
                    // (`XIAOHU_FAST_VIEW_COPY`) cannot skip a concurrent write during the
                    // lock gap, while `make_from_inner` still sees `prev_made != 0` if the
                    // view ends before `remake_retired` re-acquires the stripe.
                    self.made[index as usize]
                        .store(REMADE_AWAY, std::sync::atomic::Ordering::Release);
                    // Ensure `skip_keep_none` inside `make_from_inner` cannot
                    // skip retiring the old resource from `kept`.
                    self.null_kind[index as usize]
                        .store(NULL_KIND_OTHER, std::sync::atomic::Ordering::Relaxed);
                    true
                }
            };
            if live_view {
                self.remake_retired(index, handle);
                remade += 1;
            }
        }
        (nulled, remade)
    }

    /// Counts title descriptor slots whose `kept` resource belongs to an alias
    /// pool not in `active`.
    pub(crate) fn count_retired_pool_slots(&self, active: &[u64]) -> usize {
        if self.sampler {
            return 0;
        }
        let mut count = 0usize;
        for index in self.pool_slots.iter() {
            if self.kept.get(index as usize).is_some_and(|slot| {
                slot.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .and_then(crate::poolheap::resource_pool_id)
                    .is_some_and(|pid| !active.contains(&pid))
            }) {
                count += 1;
            }
        }
        count
    }

    /// What title slot `index` keeps alive.
    #[cfg(test)]
    pub(crate) fn kept_by(&self, index: u32) -> Option<ID3D12Resource> {
        self.kept[index as usize].lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The title slots that have to let go of a resource placed in one of
    /// `heaps` ([`HostHeap::lets_go`]): for a pass made after the title
    /// replaced its alias pool (`crate::poolheap`). Reads the slots that may
    /// show one ([`PoolSlots`]).
    pub(crate) fn slots_placed_in(&self, heaps: &[usize], handle: impl Fn(u32) -> u64) -> Vec<u32> {
        if self.sampler {
            return Vec::new();
        }
        // Many slots show the same few resources: each is asked about once.
        // (An address another resource has by the time it is met again gives
        // a wrong answer, which the next look, or the making, sets right.)
        let mut asked: std::collections::HashMap<usize, bool> = Default::default();
        let mut slots = Vec::new();
        for index in self.pool_slots.iter() {
            let placed = self.kept[index as usize].lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|kept| {
                *asked
                    .entry(windows::core::Interface::as_raw(kept) as usize)
                    .or_insert_with(|| crate::poolheap::heap_of(kept).is_some_and(|heap| heaps.contains(&heap)))
            });
            if !placed {
                continue;
            }
            let _stripe = self.lock_stripe(index);
            let made = self.made[index as usize].load(std::sync::atomic::Ordering::Relaxed);
            let [tag, i, generation] = super::read_record::<3>(handle(index));
            let view = (tag == VIEW_TAG).then(|| view_at(i, generation)).flatten();
            if self.lets_go(index, made == u64::from(generation) << 32 | u64::from(i), view.as_ref(), heaps).is_some() {
                slots.push(index);
            }
        }
        slots
    }

    /// Makes title slot `index` again from its record at `handle`, if it
    /// still has to let go of a resource placed in one of `heaps`
    /// ([`HostHeap::lets_go`]): which heap's it let go of. No submission in
    /// flight may read the slot.
    pub(crate) fn remake_placed_in(&self, index: u32, handle: u64, heaps: &[usize], fresh: &mut Refreshes) -> Option<usize> {
        let shown = || self.kept[index as usize].lock().unwrap_or_else(|e| e.into_inner()).clone();
        let before = shown()?;
        let heap = crate::poolheap::heap_of(&before)?;
        let which = heaps.iter().position(|&h| h == heap)?;
        let _ = self.make_from(index, handle, By::Drain, Again::Placed(heaps, fresh));
        (shown().as_ref() != Some(&before)).then_some(which)
    }

    /// Whether title slot `index`, whose record names `view` (none: no view,
    /// or one that has ended), has to let go of the resource it shows: one
    /// placed in one of `heaps`, those of replaced layouts of the alias pool
    /// (`crate::poolheap`), that the record no longer names. Which heap it
    /// is. `unchanged`: the slot was made from this very record. Called under
    /// the slot's stripe; of the title's objects only those are looked at
    /// that cannot end meanwhile, for the title may release one on any thread.
    fn lets_go(&self, index: u32, unchanged: bool, view: Option<&View>, heaps: &[usize]) -> Option<usize> {
        let kept = self.kept.get(index as usize)?.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
        let heap = crate::poolheap::heap_of(&kept)?;
        let which = heaps.iter().position(|&h| h == heap)?;
        let stays = unchanged
            && view.is_some_and(|view| {
                still_shows(
                    view,
                    |address| crate::shadow::copies(address, &kept),
                    |address| crate::resource::written_is(address, &kept),
                )
            });
        (!stays).then_some(which)
    }
    /// Runs `f`, a write of a slot's record, under the lock every making
    /// holds over its read of the record and its judgement
    /// (`super::event_record`).
    pub(crate) fn apart<R>(&self, index: u32, f: impl FnOnce() -> R) -> R {
        if index >= self.count {
            // No host slot can be made here, but the title write still runs.
            return f();
        }
        let lock = &self.made_locks[self.stripes.at(index)].0;
        let _made = loop {
            let guard = match lock.try_lock() {
                Ok(made) => made,
                Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => {
                    #[cfg(feature = "diagnostics")]
                    super::RECORDS[super::EVENT_WRITES_WAITED].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    lock.lock().unwrap_or_else(|e| e.into_inner())
                }
            };
            if self.ahead_slot.is_reserved(index) {
                drop(guard);
                #[cfg(feature = "diagnostics")]
                super::RECORDS[super::EVENT_WRITES_WAITED].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                self.ahead_slot.wait_not(index);
                continue;
            }
            break guard;
        };
        f()
    }

    /// Makes host slot `index` null again, as it is before its view is
    /// made: a null view of the kind it held.
    fn unmake(&self, index: u32) {
        let Some(slot) = self.made.get(index as usize) else {
            return;
        };
        let key = slot.swap(0, std::sync::atomic::Ordering::Relaxed);
        if key == 0 {
            return;
        }
        match super::view_held(key as u32, (key >> 32) as u32) {
            Some((view, _pin)) => {
                null_for_with_slot(&view, self.cpu(index), Some(self.classify_standin_slot(index)));
                self.null_kind[index as usize]
                    .store(null_kind_for(&view), std::sync::atomic::Ordering::Relaxed);
            }
            None => {
                null_view(self.cpu(index));
                self.null_kind[index as usize]
                    .store(NULL_KIND_DEFAULT_SRV, std::sync::atomic::Ordering::Relaxed);
            }
        }
        self.keep(index, None);
    }

    fn note_real_shown(&self, index: u32) {
        if let Some(table) = &self.last_real_frame
            && let Some(cell) = table.get(index as usize)
        {
            let frame = crate::frame::current().clamp(1, 0x7FFF_FFFF) as u32;
            cell.store(frame, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn mark_slot_freed(&self, index: u32) {
        if let Some(table) = &self.last_real_frame
            && let Some(cell) = table.get(index as usize)
        {
            let prev = cell.load(std::sync::atomic::Ordering::Relaxed);
            if prev != 0 {
                cell.store(prev | 0x8000_0000, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }

    fn classify_standin_slot(&self, index: u32) -> crate::texevents::StandinSlot {
        let Some(table) = &self.last_real_frame else {
            return crate::texevents::StandinSlot::FirstTime;
        };
        let Some(cell) = table.get(index as usize) else {
            return crate::texevents::StandinSlot::FirstTime;
        };
        classify_last_real_word(cell.load(std::sync::atomic::Ordering::Relaxed), crate::frame::current())
    }

    /// Up to `most` of the title slots that hold buffer views, from slot
    /// `from` up, in order.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn buffer_slots_from(&self, from: u32, most: usize) -> Vec<u32> {
        let buffers = self.buffers.lock().unwrap_or_else(|e| e.into_inner());
        buffers.slots.range(from..).take(most).copied().collect()
    }

    /// How many title slots hold buffer views.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn buffer_slot_count(&self) -> usize {
        self.buffers.lock().unwrap_or_else(|e| e.into_inner()).slots.len()
    }
}

fn flush_removed_buffers_into(
    is_buffer: &[std::sync::atomic::AtomicU64],
    slots: &mut std::collections::BTreeSet<u32>,
    removed: &mut Vec<u32>,
) {
    for idx in removed.drain(..) {
        let word = (idx as usize) >> 6;
        let bit = 1u64 << (idx & 63);
        if is_buffer
            .get(word)
            .is_some_and(|w| w.load(std::sync::atomic::Ordering::Acquire) & bit == 0)
        {
            slots.remove(&idx);
        }
    }
}

/// Monotonic epoch bumped whenever any view heap adds a changed buffer slot
/// (starts at 1 so a default-initialized `0` epoch never matches).
static BUFFER_CHANGES_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Current global buffer-view change epoch across all host view heaps.
#[inline]
pub(crate) fn buffer_changes_epoch() -> u64 {
    BUFFER_CHANGES_EPOCH.load(std::sync::atomic::Ordering::Acquire)
}

impl HostHeap {
    /// The title slots whose buffer view was written, or went, since the
    /// last call.
    pub(crate) fn buffer_changes(&self) -> (Vec<u32>, [u32; 5]) {
        let mut changed = self.changed.lock().unwrap_or_else(|e| e.into_inner());
        self.has_changed.store(false, std::sync::atomic::Ordering::Release);
        (changed.slots.drain(), std::mem::take(&mut changed.sources))
    }

    /// All pending writes and live buffer slots, including writes which
    /// removed a slot, together with the sorted, deduplicated subset that was
    /// written since the last drain. The bitmap path snapshots both under the
    /// writer locks.
    pub(crate) fn full_buffer_candidates(&self) -> (Vec<u32>, Vec<u32>, [u32; 5]) {
        if !crate::perf_flags::heap_pass_slot_bitmap() {
            let (mut slots, sources) = self.buffer_changes();
            let mut written = slots.clone();
            written.sort_unstable();
            written.dedup();
            let buffers = self.buffers.lock().unwrap_or_else(|e| e.into_inner());
            slots.extend(buffers.slots.iter().copied());
            return (slots, written, sources);
        }
        if crate::perf_flags::heap_pass_incremental_snapshot() {
            return self.incremental_buffer_candidates();
        }
        let (snapshot, written, sources) = {
            let _members = self.buffers.lock().unwrap_or_else(|e| e.into_inner());
            let mut changed = self.changed.lock().unwrap_or_else(|e| e.into_inner());
            self.has_changed.store(false, std::sync::atomic::Ordering::Release);
            let (snapshot, written) = changed.slots.take_live_and_written(&self.is_buffer);
            (snapshot, written, std::mem::take(&mut changed.sources))
        };
        (slots_from_words(&snapshot), written, sources)
    }

    fn incremental_buffer_candidates(&self) -> (Vec<u32>, Vec<u32>, [u32; 5]) {
        let _reader = self.full_reader.lock().unwrap_or_else(|e| e.into_inner());
        // Prepare the replacement before taking either writer lock.
        let replacement = BufferChanges::new(self.count, true);
        let captured = vec![0; self.is_buffer.len().div_ceil(64)].into_boxed_slice();
        let (dirty_words, sources) = {
            let mut members = self.buffers.lock().unwrap_or_else(|e| e.into_inner());
            let mut changed = self.changed.lock().unwrap_or_else(|e| e.into_inner());
            let BufferChanges::Bitmap { words, nonempty, .. } =
                std::mem::replace(&mut changed.slots, replacement)
            else {
                unreachable!("incremental recovery requires a bitmap view heap")
            };
            self.has_changed.store(false, std::sync::atomic::Ordering::Release);
            let mut dirty_words = Vec::new();
            for (group, &summary) in nonempty.iter().enumerate() {
                let mut pending = summary;
                while pending != 0 {
                    let wi = group * 64 + pending.trailing_zeros() as usize;
                    dirty_words.push((wi as u32, words[wi]));
                    pending &= pending - 1;
                }
            }
            members.recovery = Some(RecoveryWords { words, captured });
            (dirty_words, std::mem::take(&mut changed.sources))
        };
        let mut written = Vec::new();
        for (wi, word) in dirty_words {
            append_slot_word(&mut written, wi, word);
        }
        for (group, chunk) in self.is_buffer.chunks(64).enumerate() {
            let mut members = self.buffers.lock().unwrap_or_else(|e| e.into_inner());
            let recovery = members.recovery.as_mut().unwrap();
            for (offset, live) in chunk.iter().enumerate() {
                recovery.capture(group * 64 + offset, live);
            }
        }
        let recovery = self.buffers.lock().unwrap_or_else(|e| e.into_inner()).recovery.take().unwrap();
        (slots_from_words(&recovery.words), written, sources)
    }

    /// Lock-free check whether any buffer view slot has changed since the last
    /// [`HostHeap::buffer_changes`] call.
    pub(crate) fn has_buffer_changes(&self) -> bool {
        self.has_changed.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Count of pending changed buffer view slots (diagnostics).
    pub(crate) fn buffer_changes_len(&self) -> usize {
        self.changed.lock().unwrap_or_else(|e| e.into_inner()).slots.len()
    }

    /// Whether title slot `index` is among those the next
    /// [`HostHeap::buffer_changes`] gives.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn buffer_changed(&self, index: u32) -> bool {
        self.changed.lock().unwrap_or_else(|e| e.into_inner()).slots.contains(&index)
    }

    /// Whether title slot `index` shows something now: a list on the card may
    /// be reading it.
    pub(crate) fn slot_live(&self, index: u32) -> bool {
        self.made.get(index as usize).is_some_and(|made| made.load(Acquire) != 0)
    }

    /// Whether title slot `index` is null because nobody has made it yet,
    /// though the record at its `handle` names a buffer view of some memory.
    /// (Not one made for which no copy was found: no making helps it.)
    pub(crate) fn written_and_null(&self, index: u32, handle: u64) -> bool {
        if index >= self.count || self.slot_live(index) {
            return false;
        }
        let [tag, i, generation] = super::read_record::<3>(handle);
        let view = (tag == VIEW_TAG).then(|| super::view_held(i, generation)).flatten();
        view.and_then(|(view, _pin)| buffer_watch(&view)).is_some_and(|watch| watch.read.0 != 0)
    }

    /// The key of the record title slot `index` was last made from (0: null,
    /// or left for later) and that of the record at its `handle` now (0: it
    /// names no view), for the sweep of `crate::draw`'s heap pass.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn made_and_record(&self, index: u32, handle: u64) -> (u64, u64) {
        let made = self.made.get(index as usize).map_or(0, |m| m.load(std::sync::atomic::Ordering::Acquire));
        let [tag, i, generation] = super::read_record::<3>(handle);
        let record = if tag == VIEW_TAG { u64::from(generation) << 32 | u64::from(i) } else { 0 };
        (made, record)
    }

    /// Lock-free read of `index`'s bit in `is_buffer` (updated under `buffers`).
    fn is_buffer_bit(&self, index: u32) -> bool {
        let bit = 1u64 << (index & 63);
        self.is_buffer
            .get((index as usize) >> 6)
            .is_some_and(|w| w.load(std::sync::atomic::Ordering::Acquire) & bit != 0)
    }

    /// The title gave title slot `index` back to its view pool
    /// (`super::view_slot_freed`): if the slot is among those holding
    /// buffer views, the next [`HostHeap::buffer_changes`] gives it, as it
    /// does a slot written, and whatever looks at it then finds no view
    /// there; a slot held back from the pool ([`HostHeap::buffer_slot_freeing`])
    /// is given when its hold ends instead. Counted.
    pub(crate) fn buffer_slot_freed(&self, index: u32) {
        use std::sync::atomic::Ordering::{Relaxed, Release};
        FREED_SLOTS[0].fetch_add(1, Relaxed);
        if !self.is_buffer_bit(index) {
            return;
        }
        let member = if crate::perf_flags::heap_pass_slot_bitmap() {
            true
        } else {
            self.buffers.lock().unwrap_or_else(|e| e.into_inner()).slots.contains(&index)
        };
        if member {
            FREED_SLOTS[1].fetch_add(1, Relaxed);
            if !self.buffer_slot_held(index) {
                let mut changed = self.changed.lock().unwrap_or_else(|e| e.into_inner());
                changed.insert(index, None, self.trace_pass_sources);
                self.has_changed.store(true, Release);
                BUFFER_CHANGES_EPOCH.fetch_add(1, Release);
                drop(changed);
                if crate::perf_flags::heap_pass_preresolve() {
                    crate::draw::wake_heap_preresolve();
                }
            }
        }
    }

    /// Whether title slot `index` is a buffer view slot the title freed that
    /// is held back from its pool ([`HostHeap::buffer_slot_freeing`]).
    pub(crate) fn buffer_slot_held(&self, index: u32) -> bool {
        let bit = 1u64 << (index & 63);
        // `make_from` and `buffer_slot_freeing` both hold `made_locks` for
        // `index`'s stripe, so a making that runs after `buffer_slot_freeing`
        // (and after `defer` clears the tag) sees the bit under that mutex.
        // Acquire pairs with `set_buffer_held`'s Release for the heap pass's
        // unlocked pre-check (`crate::draw`, which also rechecks after `mirror`
        // takes the stripe lock).
        self.buffer_held
            .get((index as usize) >> 6)
            .is_some_and(|w| w.load(std::sync::atomic::Ordering::Acquire) & bit != 0)
    }

    /// Sets or clears the hold of title slot `index`; whether it was set.
    fn set_buffer_held(&self, index: u32, held: bool) -> bool {
        use std::sync::atomic::Ordering::AcqRel;
        let bit = 1u64 << (index & 63);
        let Some(w) = self.buffer_held.get((index as usize) >> 6) else {
            return false;
        };
        // AcqRel: Release pairs with `buffer_slot_held`'s Acquire; Acquire on
        // return pairs with the Release of the free that set the bit.
        let was = if held { w.fetch_or(bit, AcqRel) } else { w.fetch_and(!bit, AcqRel) };
        was & bit != 0
    }

    /// The title is about to free title slot `index`, and the free is held
    /// back from its pool until no list in flight can pick the slot
    /// (`crate::slotfree`; told by `super::view_slot_freeing`): a slot that
    /// holds a buffer view keeps its host slot, its stride and its place
    /// among the buffer slots until [`HostHeap::buffer_slot_returning`],
    /// as a slot that showed a texture keeps it (`crate::texevents::freed_held`).
    pub(crate) fn buffer_slot_freeing(&self, index: u32) {
        if index >= self.count {
            return;
        }
        // Acquire the slot's stripe lock so any in-progress making updates
        // `is_buffer` before we check it, and every later making observes the
        // hold bit through the same mutex rather than relying on fence
        // ordering. (`note_buffer` updates `is_buffer` only under this lock.)
        let _stripe = self.lock_stripe(index);
        if self.is_buffer_bit(index) {
            self.set_buffer_held(index, true);
        }
    }

    /// [`HostHeap::buffer_slot_freeing`] (if `hold`) and then `end`, the end
    /// of the slot's record, in one hold of the slot's stripe: a making of the
    /// slot comes before both or after both ([`HostHeap::apart`]).
    pub(crate) fn slot_freeing(&self, index: u32, hold: bool, end: impl FnOnce()) {
        self.apart(index, || {
            if hold && self.is_buffer_bit(index) {
                self.set_buffer_held(index, true);
            }
            end();
        });
    }

    /// `crate::slotfree` is about to give title slot `index` back to the
    /// title's pool: a hold of [`HostHeap::buffer_slot_freeing`] ends, and a
    /// buffer view slot is given by the next [`HostHeap::buffer_changes`],
    /// whose look at it finds no view there and makes it null.
    pub(crate) fn buffer_slot_returning(&self, index: u32) {
        use std::sync::atomic::Ordering::Release;
        let was_held = self.set_buffer_held(index, false);
        if was_held {
            // Advance `shift_epoch` when a held buffer slot returns so
            // `PromotedStageCache` / `StageSkipKey` cannot treat a reused slot
            // as unchanged even if its old and new shifts are both zero.
            if let Some(s) = &self.shifts {
                s.1.epoch.fetch_add(1, Release);
            }
        }
        if was_held || self.is_buffer_bit(index) {
            let mut changed = self.changed.lock().unwrap_or_else(|e| e.into_inner());
            changed.insert(index, None, self.trace_pass_sources);
            self.has_changed.store(true, Release);
            BUFFER_CHANGES_EPOCH.fetch_add(1, Release);
            drop(changed);
            if crate::perf_flags::heap_pass_preresolve() {
                crate::draw::wake_heap_preresolve();
            }
        }
    }

    /// Removes slots whose `is_buffer` bit was cleared lock-free during batched
    /// heap-pass nulling from `self.buffers.slots` under a single mutex hold.
    /// Re-checks the atomic `is_buffer` bit under the lock so a concurrent
    /// re-insertion into the same slot is never lost.
    pub(crate) fn flush_removed_buffers(&self, removed: &mut Vec<u32>) {
        if removed.is_empty() {
            return;
        }
        let mut buffers = self.buffers.lock().unwrap_or_else(|e| e.into_inner());
        flush_removed_buffers_into(&self.is_buffer, &mut buffers.slots, removed);
    }

    /// Records what title slot `index` now holds for shaders that pick
    /// buffers from the heap: its element stride in the table, and whether
    /// it is a buffer view at all. Returns the computed `SLOT_STRIDES` dword
    /// so callers do not recompute `view_stride_word`.
    fn note_buffer(&self, index: u32, view: Option<&View>, by: By, prev_made: u64) -> u32 {
        self.note_buffer_with_batch(index, view, by, prev_made, None)
    }

    fn note_buffer_with_batch(
        &self,
        index: u32,
        view: Option<&View>,
        by: By,
        prev_made: u64,
        batch: Option<&mut HeapResolveBatch>,
    ) -> u32 {
        if self.sampler {
            return 0;
        }
        // Counted: slots written with a placed texture view, and with a
        // view of a texture object.
        match view {
            Some(View::Placed(false, resource, _)) if resource[0] != 1 => {
                PLACED_TEXTURE_SLOTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            Some(View::Shader(r, _)) if crate::resource::buffer_bytes(*r as crate::object::This).is_none() => {
                OBJECT_TEXTURE_SLOTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            _ => {}
        }
        let opt = crate::perf_flags::opt_view_mirror();
        // The stride, and in the bits above `VIEW_STRIDE_BITS` whether the
        // view is a typed one of an integer format (its d16 accesses move
        // bits); readers of the stride mask them off.
        let stride_info = view.and_then(view_stride_and_kind);
        let is_buffer = stride_info.is_some();
        let stride_val = stride_info.map_or(0, |(stride, kind)| stride | kind);
        if let Some((_, strides)) = &self.strides {
            strides.write(index, stride_val);
        }
        let word = (index as usize) >> 6;
        let bit = 1u64 << (index & 63);
        let no_renote = crate::perf_flags::opt_heap_pass_no_renote();
        let mark_existing = note_buffer_marks_existing(no_renote, by, prev_made);
        if !is_buffer {
            if opt
                && self
                    .is_buffer
                    .get(word)
                    .is_some_and(|w| w.load(std::sync::atomic::Ordering::Relaxed) & bit == 0)
            {
                return stride_val;
            }
            // Batched heap-pass removal (`XIAOHU_HEAP_PASS_PRERESOLVE`): avoid
            // serializing parallel workers on `self.buffers.lock()` per freed
            // slot. Clear `is_buffer` atomically here and defer `BTreeSet::remove`
            // to `flush_removed_buffers` once per chunk/worker.
            if let Some(batch) = batch
                && by == By::HeapPass
                && no_renote
                && !cfg!(feature = "diagnostics")
                && !crate::perf_flags::heap_pass_incremental_snapshot()
                && let Some(w) = self.is_buffer.get(word)
            {
                let previous = w.fetch_and(!bit, std::sync::atomic::Ordering::Release);
                if previous & bit != 0 && !crate::perf_flags::heap_pass_slot_bitmap() {
                    batch.removed_buffers.push(index);
                }
                return stride_val;
            }
        } else if !mark_existing
            && self
                .is_buffer
                .get(word)
                .is_some_and(|w| w.load(std::sync::atomic::Ordering::Relaxed) & bit != 0)
        {
            // Membership is already present under this slot's stripe, and
            // the event policy does not require another dirty notification.
            return stride_val;
        }
        let mut buffers = self.buffers.lock().unwrap_or_else(|e| e.into_inner());
        let bitmap_only = !cfg!(feature = "diagnostics") && crate::perf_flags::heap_pass_slot_bitmap();
        if let Some(recovery) = &mut buffers.recovery {
            recovery.capture(word, &self.is_buffer[word]);
        }
        let was = if is_buffer {
            let previous = self.is_buffer[word].fetch_or(bit, std::sync::atomic::Ordering::Release);
            let inserted = if bitmap_only {
                previous & bit == 0
            } else {
                let set_inserted = buffers.slots.insert(index);
                set_inserted || (crate::perf_flags::heap_pass_preresolve() && previous & bit == 0)
            };
            note_buffer_should_change(no_renote, by, prev_made, true, inserted)
        } else {
            let previous = self.is_buffer[word].fetch_and(!bit, std::sync::atomic::Ordering::Release);
            let removed = if bitmap_only { previous & bit != 0 } else { buffers.slots.remove(&index) };
            note_buffer_should_change(no_renote, by, prev_made, false, removed)
        };
        drop(buffers);
        if was {
            let mut changed = self.changed.lock().unwrap_or_else(|e| e.into_inner());
            changed.insert(index, Some(by), self.trace_pass_sources);
            self.has_changed.store(true, std::sync::atomic::Ordering::Release);
            BUFFER_CHANGES_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Release);
            drop(changed);
            if crate::perf_flags::heap_pass_preresolve() {
                crate::draw::wake_heap_preresolve();
            }
        }
        stride_val
    }

    /// Maintains the lock-free bitmap of populated dynamic `kept` slots
    /// (`XIAOHU_DESC_RELEASE_BITMAP`). Called while holding `self.kept[index]`.
    #[inline]
    fn set_dynamic_kept_bit(&self, index: u32, present: bool) {
        if let Some(at) = index.checked_sub(self.dynamic_base)
            && at < self.dynamic
            && let Some(w) = self.dynamic_kept_bits.get((at as usize) >> 6)
        {
            let bit = 1u64 << (at & 63);
            if present {
                w.fetch_or(bit, std::sync::atomic::Ordering::Release);
            } else {
                w.fetch_and(!bit, std::sync::atomic::Ordering::Release);
            }
        }
    }

    /// Gives back `n` dynamic slots from `first` (an index [`dynamic`]
    /// returned).
    ///
    /// [`dynamic`]: HostHeap::dynamic
    pub(crate) fn release(&self, first: u32, n: u32) {
        let Some(at) = first.checked_sub(self.dynamic_base) else {
            return;
        };
        let old = if crate::perf_flags::desc_release_bitmap() {
            give_back_bitmap(
                &self.next,
                &self.kept,
                &self.dynamic_kept_bits,
                self.dynamic_base,
                self.dynamic,
                at,
                n,
                |given| {
                    self.free.fetch_add(given, std::sync::atomic::Ordering::Relaxed);
                    self.too_long.store(u32::MAX, std::sync::atomic::Ordering::Relaxed);
                },
            )
        } else {
            give_back(&self.next, &self.kept, self.dynamic_base, self.dynamic, at, n, |given| {
                self.free.fetch_add(given, std::sync::atomic::Ordering::Relaxed);
                self.too_long.store(u32::MAX, std::sync::atomic::Ordering::Relaxed);
            })
        };
        if !old.is_empty() {
            let _z = xiaohu_tracy::zone!("heap: retire dynamic old");
            crate::host::retire_com_batch(old);
        }
    }

    /// Gives back a batch of `(first, n)` dynamic slot ranges. When `drain_kept`
    /// is `false` (all slots in `ranges` were populated by list-held paths that
    /// never wrote `self.kept`, `XIAOHU_RAW_AT_LIST_HELD`), skips per-slot `kept`
    /// mutex drains and frees in a single lock hold.
    pub(crate) fn release_batch_opt(
        &self,
        ranges: impl IntoIterator<Item = (u32, u32)>,
        drain_kept: bool,
    ) {
        if !drain_kept {
            release_dynamic_batch_no_kept(
                &self.next,
                &self.free,
                &self.too_long,
                self.dynamic_base,
                self.dynamic,
                ranges,
            );
            return;
        }
        let retired = if crate::perf_flags::desc_release_bitmap() {
            release_dynamic_batch_bitmap(
                &self.next,
                &self.free,
                &self.too_long,
                self.dynamic_base,
                self.dynamic,
                &self.kept,
                &self.dynamic_kept_bits,
                ranges,
            )
        } else {
            release_dynamic_batch(
                &self.next,
                &self.free,
                &self.too_long,
                self.dynamic_base,
                self.dynamic,
                &self.kept,
                ranges,
            )
        };
        if !retired.is_empty() {
            let _z = xiaohu_tracy::zone!("heap: retire dynamic old");
            crate::host::retire_com_batch(retired);
        }
    }

    /// Why slot `index` reads nothing although made from a placed texture
    /// view or a buffer view, or that its buffer view is structured and
    /// read raw (`crate::nullviews`; 0: it does not, or holds no such view).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn null_why(&self, index: u32) -> u8 {
        self.null_why.get(index as usize).map_or(0, |w| w.load(std::sync::atomic::Ordering::Relaxed))
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn set_null_why(&self, index: u32, why: u8) {
        if let Some(w) = self.null_why.get(index as usize) {
            w.store(why, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Makes slot `index` read nothing: a null view, or a plain sampler.
    pub(crate) fn make_null(&self, index: u32) {
        self.make_null_with_batch(index, None);
    }

    fn make_null_with_batch(&self, index: u32, batch: Option<&mut HeapResolveBatch>) {
        if self.sampler {
            self.null_sampler(index);
        } else {
            null_view(self.cpu(index));
        }
        self.set_shift(index, 0);
        self.set_stride(index, 0);
        #[cfg(feature = "diagnostics")]
        self.set_null_why(index, 0);
        if !self.held_by_lists(index) {
            self.keep_with_batch(index, None, batch);
        }
    }

    /// Whether slot `index` keeps nothing itself: a slot past the title's.
    /// What a list's single slot shows is held by the list, and what
    /// another user kept in the slot went when the slot was given back
    /// ([`HostHeap::release`]).
    fn held_by_lists(&self, index: u32) -> bool {
        index >= self.count
    }

    /// Makes slot `index` (a single slot of a list) from `view`, a null view if the host cannot: the host resource it
    /// shows, for the list to hold.
    pub(crate) fn make_held(&self, index: u32, view: &View) -> Option<ID3D12Resource> {
        #[cfg(feature = "diagnostics")]
        {
            crate::nullviews::clear();
            crate::nullviews::path(crate::nullviews::PATH_LIST);
        }
        // A sampler's record in a view heap is never made (`sampler_in_views`):
        // the null-view path below covers it.
        let kept = if !self.sampler && sampler_in_views(view, "a slot made for a list") {
            None
        } else {
            make(view, self.cpu(index))
        };
        if kept.is_none() {
            null_for(view, self.cpu(index));
        }
        let stride_word = if kept.is_some() { view_stride_word(view) } else { 0 };
        let shift = shift_for_stride(kept.as_ref().map_or(0, |k| k.1), stride_word);
        self.set_shift(index, shift);
        self.set_stride(index, stride_word);
        let kept = kept.map(|k| k.0);
        #[cfg(feature = "diagnostics")]
        self.set_null_why(index, crate::nullviews::last());
        #[cfg(feature = "diagnostics")]
        if let Some(Some(resource)) = &kept {
            crate::host::shown_after_let_go(resource, index, "held by a list");
        }
        kept.flatten()
    }

    /// Makes slot `index` (as [`HostHeap::make_held`]) a null view of the
    /// kind `view` is.
    pub(crate) fn make_null_for(&self, index: u32, view: &View) {
        null_for_with_slot(view, self.cpu(index), Some(crate::texevents::StandinSlot::Staged));
        self.set_shift(index, 0);
        self.set_stride(index, 0);
    }

    /// Slot `index` now views `resource` (or nothing of the host's).
    fn keep(&self, index: u32, resource: Option<ID3D12Resource>) {
        self.keep_with_batch(index, resource, None);
    }

    fn keep_with_batch(
        &self,
        index: u32,
        resource: Option<ID3D12Resource>,
        batch: Option<&mut HeapResolveBatch>,
    ) {
        use windows::core::Interface;
        #[cfg(feature = "diagnostics")]
        if let Some(resource) = &resource {
            crate::host::shown_after_let_go(resource, index, "kept by the slot");
        }
        if let Some(slot) = self.kept.get(index as usize) {
            let mut kept = crate::lockzone::lock_zone_fine!(slot, "wait: heap kept", "hold: heap kept");
            if crate::perf_flags::opt_heap_pass_opt()
                && let (Some(cur), Some(new)) = (kept.as_ref(), resource.as_ref())
                && cur.as_raw() == new.as_raw()
            {
                if crate::perf_flags::desc_mirror_fast() {
                    drop(kept);
                    drop(resource);
                }
                return;
            }
            let shown = resource.as_ref().map(|resource| resource.as_raw() as usize);
            let old = std::mem::replace(&mut *kept, resource);
            self.set_dynamic_kept_bit(index, shown.is_some());
            self.pool_slots.shows(index, shown);
            drop(kept);
            // A running submission may still read the old resource through
            // this slot.
            if let Some(old) = old {
                if let Some(batch) = batch {
                    batch.retired_com.push(old);
                } else {
                    crate::host::retire_com_one(old);
                }
            }
        }
    }

    /// Slot `index` now views `resource`. A slot that held it already is
    /// left as it is: the views made at a bind are nearly all of one buffer
    /// (the fed heap's), and a reference taken and the old one
    /// retired for each is a count all recording threads write, and with a
    /// submission running a lock they share and an allocation.
    fn keep_shown(&self, index: u32, resource: &ID3D12Resource) {
        use windows::core::Interface;
        #[cfg(feature = "diagnostics")]
        crate::host::shown_after_let_go(resource, index, "kept by the slot");
        if let Some(slot) = self.kept.get(index as usize) {
            let mut kept = crate::lockzone::lock_zone_fine!(slot, "wait: heap kept", "hold: heap kept");
            if kept.as_ref().is_some_and(|k| k.as_raw() == resource.as_raw()) {
                return;
            }
            let old = kept.replace(resource.clone());
            self.set_dynamic_kept_bit(index, true);
            self.pool_slots.shows(index, Some(resource.as_raw() as usize));
            drop(kept);
            // As in `keep`.
            if let Some(old) = old {
                crate::host::retire_com_one(old);
            }
        }
    }

    /// Makes slot `index` (a dynamic one) a raw buffer view of `len` bytes
    /// of `buffer` from byte `offset` (a multiple of 16): a root SRV with a
    /// size, whose reads past it return zeros instead of reaching whatever
    /// the host placed after the buffer. Only a successful view may be
    /// named by a list or by the heap's range.
    pub(crate) fn raw_at(&self, index: u32, buffer: &ID3D12Resource, offset: u64, len: u64) -> Option<()> {
        self.raw_at_inner(index, buffer, offset, len, true)
    }

    /// As [`HostHeap::raw_at`] for a dynamic slot whose `buffer` is already
    /// held alive by the recording `HostList` for the entire lifetime of the
    /// submission (`XIAOHU_RAW_AT_LIST_HELD`): skips `HostHeap::keep_shown`
    /// mutex lock and COM `AddRef`/`Release` churn.
    pub(crate) fn raw_at_list_held(&self, index: u32, buffer: &ID3D12Resource, offset: u64, len: u64) -> Option<()> {
        self.raw_at_inner(index, buffer, offset, len, false)
    }

    fn raw_at_inner(
        &self,
        index: u32,
        buffer: &ID3D12Resource,
        offset: u64,
        len: u64,
        keep_in_slot: bool,
    ) -> Option<()> {
        self.set_shift(index, 0);
        self.set_stride(index, 0);
        let Some(host) = host() else {
            self.keep(index, None);
            return None;
        };
        let Some((first_element, elements)) = raw_view_elements(offset, len, None) else {
            REFUSED_VIEWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.null_raw_at(index);
            if keep_in_slot {
                self.keep(index, None);
            }
            return None;
        };
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: first_element,
                    NumElements: elements,
                    StructureByteStride: 0,
                    Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                },
            },
        };
        if srv_exceeds_element_limit(&host.device, first_element, elements, 4) {
            REFUSED_VIEWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.null_raw_at(index);
            if keep_in_slot {
                self.keep(index, None);
            }
            return None;
        }
        let Some(buffer) = crate::byteviews::srv(&host.device, buffer, &desc, 4, self.cpu(index)) else {
            REFUSED_VIEWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.keep(index, None);
            return None;
        };
        if keep_in_slot {
            self.keep_shown(index, buffer);
        } else {
            #[cfg(feature = "diagnostics")]
            crate::host::shown_after_let_go(buffer, index, "held by a list");
        }
        Some(())
    }

    /// Makes slot `index` (a dynamic one) a raw buffer view that reads
    /// zeros.
    pub(crate) fn null_raw_at(&self, index: u32) {
        if let Some(host) = host() {
            null_buffer_view(&host.device, self.cpu(index));
        }
        self.set_shift(index, 0);
        self.set_stride(index, 0);
        if !crate::perf_flags::raw_at_list_held() || !self.held_by_lists(index) {
            self.keep(index, None);
        }
    }

    /// Makes slot `index` (a dynamic one) a null SRV matching a promoted
    /// binding's DXIL resource kind (`dxil_kind`) and component type
    /// (`elem_type`: `5` = U32, `9` = F32, `0` = raw buffer).
    pub(crate) fn null_srv_at(&self, index: u32, dxil_kind: u8, elem_type: u8) {
        if dxil_kind == 11 {
            self.null_raw_at(index);
            return;
        }
        let Some(host) = host() else { return };
        let format = if elem_type == 5 {
            DXGI_FORMAT_R32G32B32A32_UINT
        } else {
            DXGI_FORMAT_R8G8B8A8_UNORM
        };
        let desc = match dxil_kind {
            1 => D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE1D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture1D: D3D12_TEX1D_SRV {
                        MipLevels: 1,
                        ..Default::default()
                    },
                },
            },
            4 => D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE3D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture3D: D3D12_TEX3D_SRV {
                        MipLevels: 1,
                        ..Default::default()
                    },
                },
            },
            6 => D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE1DARRAY,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture1DArray: D3D12_TEX1D_ARRAY_SRV {
                        MipLevels: 1,
                        ArraySize: 1,
                        ..Default::default()
                    },
                },
            },
            7 => D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2DArray: D3D12_TEX2D_ARRAY_SRV {
                        MipLevels: 1,
                        ArraySize: 1,
                        ..Default::default()
                    },
                },
            },
            9 => D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURECUBEARRAY,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    TextureCubeArray: D3D12_TEXCUBE_ARRAY_SRV {
                        MipLevels: 1,
                        NumCubes: 1,
                        ..Default::default()
                    },
                },
            },
            _ => D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV {
                        MipLevels: 1,
                        ..Default::default()
                    },
                },
            },
        };
        // SAFETY: a slot of our heap; a null resource is allowed with a desc.
        unsafe {
            host.device
                .CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), self.cpu(index))
        };
        crate::shows::wrote(self.cpu(index), None, "null promoted srv");
        self.set_shift(index, 0);
        self.set_stride(index, 0);
        if !crate::perf_flags::raw_at_list_held() || !self.held_by_lists(index) {
            self.keep(index, None);
        }
    }

    /// Makes slot `index` (a dynamic one) a raw unordered access view of
    /// `len` bytes of `buffer` from byte `offset` (a multiple of 16): a
    /// root UAV with a size, whose accesses past it do nothing instead of
    /// reaching whatever the host placed after the buffer.
    pub(crate) fn raw_uav_at(&self, index: u32, buffer: &ID3D12Resource, offset: u64, len: u64) {
        let Some(host) = host() else { return };
        // SAFETY: live D3D12 buffer resource.
        let width = unsafe { buffer.GetDesc().Width };
        let Some((first_element, elements)) = raw_view_elements(offset, len, Some(width)) else {
            REFUSED_VIEWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.null_raw_uav_at(index);
            return;
        };
        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    FirstElement: first_element,
                    NumElements: elements,
                    StructureByteStride: 0,
                    CounterOffsetInBytes: 0,
                    Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                },
            },
        };
        // SAFETY: a slot of our heap and a live buffer covering the range.
        unsafe {
            host.device.CreateUnorderedAccessView(
                buffer,
                None::<&ID3D12Resource>,
                Some(&desc),
                self.cpu(index),
            );
            crate::shows::wrote(self.cpu(index), Some(buffer), "as a root view's raw buffer view")
        };
        self.set_shift(index, 0);
        self.set_stride(index, 0);
        self.keep_shown(index, buffer);
    }

    /// Makes slot `index` (a dynamic one) a raw unordered access view of
    /// nothing: reads give zeros, writes are dropped.
    pub(crate) fn null_raw_uav_at(&self, index: u32) {
        self.keep(index, None);
        self.set_shift(index, 0);
        self.set_stride(index, 0);
        let Some(host) = host() else { return };
        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    NumElements: 1,
                    Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                    ..Default::default()
                },
            },
        };
        // SAFETY: a slot of our heap; a null resource is allowed with a desc.
        unsafe {
            host.device.CreateUnorderedAccessView(
                None::<&ID3D12Resource>,
                None::<&ID3D12Resource>,
                Some(&desc),
                self.cpu(index),
            )
        };
        crate::shows::wrote(self.cpu(index), None, "null");
    }

    /// Makes dynamic slot `index` a 2D texture UAV of `texture` at `mip_slice`
    /// in this shader-visible heap (`reflect_fast::clear_u31` / `clamp_u31`
    /// zero-`SetDescriptorHeaps` fast path).
    pub(crate) fn uav_2d_at(
        &self,
        index: u32,
        texture: &ID3D12Resource,
        format: DXGI_FORMAT,
        mip_slice: u32,
    ) {
        let Some(host) = host() else { return };
        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: format,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_UAV {
                    MipSlice: mip_slice,
                    PlaneSlice: 0,
                },
            },
        };
        // SAFETY: dynamic slot of our heap and live texture resource.
        unsafe {
            host.device.CreateUnorderedAccessView(
                texture,
                None::<&ID3D12Resource>,
                Some(&desc),
                self.cpu(index),
            );
        }
        crate::shows::wrote(self.cpu(index), Some(texture), "as a 2D texture UAV");
        self.set_shift(index, 0);
        self.set_stride(index, 0);
        self.keep_shown(index, texture);
    }

    /// Makes dynamic slot `index` a view of the first mip of the 2D
    /// `texture` in this shader-visible heap ([`crate::refl_calm`]).
    pub(crate) fn srv_2d_at(&self, index: u32, texture: &ID3D12Resource, format: DXGI_FORMAT) {
        let Some(host) = host() else { return };
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: format,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
            },
        };
        // SAFETY: dynamic slot of our heap and live texture resource.
        unsafe { host.device.CreateShaderResourceView(texture, Some(&desc), self.cpu(index)) };
        crate::shows::wrote(self.cpu(index), Some(texture), "as a 2D texture SRV");
        self.set_shift(index, 0);
        self.set_stride(index, 0);
        self.keep_shown(index, texture);
    }

    /// The shader-visible handle of slot `index`.
    pub(crate) fn gpu_handle(&self, index: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: self.gpu + u64::from(index) * u64::from(self.step),
        }
    }

    pub(crate) fn cpu(&self, index: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: self.cpu + index as usize * self.step as usize,
        }
    }
}

/// Per-worker batching of COM retirements and `buffers.slots` removals during
/// `heap_buffers` / background pre-resolve (`XIAOHU_HEAP_PASS_PRERESOLVE`),
/// replacing up to tens of thousands of per-slot mutex acquisitions on
/// `pool_free` bursts with one lock per chunk/worker.
#[derive(Default)]
pub(crate) struct HeapResolveBatch {
    retired_com: Vec<ID3D12Resource>,
    removed_buffers: Vec<u32>,
}

impl HeapResolveBatch {
    pub(crate) fn flush(&mut self, host: &HostHeap) {
        if !self.retired_com.is_empty() {
            crate::host::retire_com_batch(std::mem::take(&mut self.retired_com));
        }
        if !self.removed_buffers.is_empty() {
            host.flush_removed_buffers(&mut self.removed_buffers);
        }
    }
}

/// Outcome of background worker pre-resolution of one slot
/// ([`HostHeap::mirror_heap_slot_preresolve`]).
pub(crate) enum PreResolveSlot {
    /// Slot was resolved cleanly (either a backed buffer view, an already-made
    /// slot, or a freed/null slot) and is ready to update `Picks`.
    Resolved(HeapSlotMirrored),
    /// Slot could not be safely pre-resolved yet (unbacked buffer view, open
    /// write lock on a buffer object, un-mirrored non-buffer view, or null
    /// fallback); left untouched for a later retry or foreground `heap_buffers`.
    Deferred,
    /// As `Deferred`, of a view the worker never makes: a writable buffer's, or
    /// one of no buffer. Nothing but a new record in the slot changes that
    /// (`XIAOHU_PRERESOLVE_ASIDE`).
    Never,
}

/// Result of mirroring one title slot for `draw::State::heap_buffers`
/// ([`HostHeap::mirror_heap_slot`]): combines descriptor materialization,
/// table-entry extraction, and buffer-copy resolution into one pass.
pub(crate) struct HeapSlotMirrored {
    pub(crate) alive: bool,
    pub(crate) entry: Option<u32>,
    #[allow(clippy::type_complexity)]
    pub(crate) watched: Option<(Option<(std::sync::Arc<crate::shadow::Shadow>, u64, u64)>, (u64, u64))>,
    #[cfg(feature = "diagnostics")]
    pub(crate) view: Option<View>,
}

/// Buffer range, extent, and host copy already resolved inside [`make_with_buffer`]
/// while creating a buffer descriptor, handed back to [`buffer_copy_watched_with`]
/// so `heap_buffers` and `stage` do not look up the same shadow twice per slot.
pub(super) struct PrefoundBuffer {
    range: Option<(u64, u64)>,
    extent: (u64, u64),
    pub(super) found: Option<crate::shadow::Found>,
}

impl HostHeap {
    /// Makes host slot `index` from the record the title has at `handle`
    /// again, changed or not (`super::remake`), as `by` makes it: as
    /// [`HostHeap::mirror_by`], with the record taken for changed
    /// ([`HostHeap::make_from`]'s `again`).
    pub(crate) fn remake(&self, index: u32, handle: u64, by: By) {
        #[cfg(feature = "diagnostics")]
        super::RECORDS[super::REMADE].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let _ = self.make_from(index, handle, by, Again::Yes);
    }

    /// [`HostHeap::remake`] on a thread that did not write the record: the
    /// title may write it meanwhile, also with `by` its own write
    /// ([`HostHeap::take_over`]).
    pub(crate) fn remake_apart(&self, index: u32, handle: u64, by: By) {
        #[cfg(feature = "diagnostics")]
        super::RECORDS[super::REMADE].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let _ = self.make_from(index, handle, by, Again::Apart);
    }

    /// Like [`HostHeap::remake`] for [`HostHeap::retire_pool_slots`]: keeps
    /// `made[index]` invalidated until the replacement descriptor and `kept`
    /// resource are installed, and clears `made[index]` to `0` if no new host
    /// resource was bound (e.g. a `View::Placed` texture whose retired pool is
    /// gone and not yet replaced) so `can_skip_same_write` and subsequent
    /// `mirror` calls will rewrite the slot once a new resource exists.
    fn remake_retired(&self, index: u32, handle: u64) {
        #[cfg(feature = "diagnostics")]
        super::RECORDS[super::REMADE].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let _ = self.make_from_inner(index, handle, By::Drain, Again::Yes, false, false, true, false, None, &mut None);
    }

    pub(super) fn rebind_pending(&self, heap: &super::Heap, fresh: &mut Refreshes) {
        // Release pending_rebinds before acquiring any making stripe.
        for (index, pending) in self.buffer_users.pending() {
            if let Some(handle) = heap.handle(index) {
                self.make_from(index, handle, By::Drain, Again::Rebind(pending, fresh));
            }
        }
    }

    /// Keep the shared slots and their resources through this list's last
    /// execution, including lists that skip the once-per-frame pass.
    pub(crate) fn hold_buffers<'a>(&'a self, list: &'a crate::host::HostList) -> Option<BufferPass<'a>> {
        if !list.first(Arc::as_ptr(&self.buffer_users) as usize) {
            return None;
        }
        list.hold_buffers(self.buffer_users.read());
        list.hold(Box::new(self.kept.clone()));
        Some(BufferPass(self))
    }

    /// To make written slots at a submission (`crate::draw::before_submission`),
    /// whose lists hold the heap already ([`HostHeap::hold_buffers`]).
    pub(crate) fn pass_at_submission(&self) -> BufferPass<'_> {
        BufferPass(self)
    }

    /// [`HostHeap::mirror_by`] for a draw (`for_draw`), else as at the
    /// title's write of the record.
    pub(crate) fn mirror(&self, index: u32, handle: u64, for_draw: bool) -> Option<View> {
        self.mirror_by(index, handle, if for_draw { By::Draw } else { By::Write })
    }

    /// Makes host slot `index` from the record the title has at `handle`
    /// if it changed since, and returns the view recorded there. Buffer
    /// views are made only for draws ([`By::Draw`]), which also copy their
    /// data: a host copy of a buffer is made on first use. `None` too for a
    /// slot [`By::Ahead`] leaves to the drain.
    pub(crate) fn mirror_by(&self, index: u32, handle: u64, by: By) -> Option<View> {
        self.make_from(index, handle, by, Again::No)
    }

    /// [`HostHeap::mirror_by`] when the caller does not need the returned `View`.
    pub(crate) fn mirror_by_discard(&self, index: u32, handle: u64, by: By) {
        let _ = self.make_from_inner(index, handle, by, Again::No, false, false, false, false, None, &mut None);
    }

    /// Whether a title `copy_simple` writing identical 32 bytes at `index` can
    /// provably skip `mirror(dst, By::Write)`: the host slot already holds the
    /// view for `key`, the view's generation is still alive, and no `texevents`
    /// hold exists on any slot.
    #[inline]
    pub(super) fn can_skip_same_write(&self, index: u32, i: u32, generation: u32, key: u64) -> bool {
        index < self.count
            && key != 0
            // (`SeqCst`: with the end of `super::writing`, for `HostHeap::take_over`.)
            && self.made[index as usize].load(std::sync::atomic::Ordering::SeqCst) == key
            && crate::texevents::holding_count() == 0
            && super::view_generation_alive(i, generation)
    }

    /// Verify helper (`XIAOHU_FAST_VIEW_COPY=verify`): snapshot of `(made, null_kind, kept_raw_ptr)`
    /// for slot `index` so before/after states can be compared side by side.
    pub(super) fn slot_state_snapshot(&self, index: u32) -> Option<(u64, u8, usize)> {
        use std::sync::atomic::Ordering::Acquire;
        use windows::core::Interface;
        if index >= self.count {
            return None;
        }
        let made = self.made[index as usize].load(Acquire);
        let null_kind = self.null_kind[index as usize].load(Acquire);
        let kept = self
            .kept
            .get(index as usize)
            .and_then(|k| k.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|r| r.as_raw() as usize))
            .unwrap_or(0);
        Some((made, null_kind, kept))
    }

    /// Mirrors slot `index` for `draw::State::heap_buffers` and resolves its
    /// table entry and watched buffer copy without a second `read_record`,
    /// `buffer_range`, `buffer_extent`, or `shadow::found`.
    #[allow(dead_code)]
    pub(crate) fn mirror_heap_slot(&self, index: u32, handle: u64) -> HeapSlotMirrored {
        self.mirror_heap_slot_with_batch(index, handle, None)
    }

    /// Like [`HostHeap::mirror_heap_slot`], batching COM retirements and
    /// freed-slot `buffers.slots` removals into `batch`
    /// (`XIAOHU_HEAP_PASS_PRERESOLVE`).
    #[allow(dead_code)]
    pub(crate) fn mirror_heap_slot_batched(
        &self,
        index: u32,
        handle: u64,
        batch: &mut HeapResolveBatch,
    ) -> HeapSlotMirrored {
        self.mirror_heap_slot_with_batch(index, handle, Some(batch))
    }

    fn mirror_heap_slot_with_batch(
        &self,
        index: u32,
        handle: u64,
        batch: Option<&mut HeapResolveBatch>,
    ) -> HeapSlotMirrored {
        let mut pin = None;
        let (view, entry, prefound, _) =
            self.make_from_inner(index, handle, By::HeapPass, Again::No, true, true, false, false, batch, &mut pin);
        let Some(view) = view else {
            return HeapSlotMirrored {
                alive: false,
                entry: None,
                watched: None,
                #[cfg(feature = "diagnostics")]
                view: None,
            };
        };
        let watched = buffer_copy_watched_with(&view, prefound).map(|(found, watch)| {
            let copy = found.map(|((shadow, address, len), _)| {
                #[cfg(feature = "diagnostics")]
                if self.shows(index, &shadow.buffer) == Some(false) {
                    crate::draw::HEAP_VIEWS_ELSEWHERE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                (shadow.shared(), address, address + len)
            });
            (copy, watch)
        });
        HeapSlotMirrored {
            alive: true,
            entry,
            watched,
            #[cfg(feature = "diagnostics")]
            view: Some(view),
        }
    }

    /// Ends the background pre-resolve worker's part in this heap: called
    /// by the heap's first foreground buffer view pass (and every later
    /// one) under `draw`'s `HEAP_PICKS`, before the pass makes any slot.
    ///
    /// The worker asks under each slot's making stripe
    /// ([`HostHeap::make_from_inner`], `preresolve_only`) and makes nothing
    /// once this is set. So a slot of a chunk it still had in flight is
    /// either made before the pass's own making of that slot, which takes
    /// the same stripe after this store and then records what the slot
    /// shows, or not made by the worker at all: nothing of the worker's
    /// lands behind the pass. (`SeqCst` on both sides: the argument needs
    /// the store and the worker's load in one order with the stripe.)
    pub(crate) fn close_preresolve(&self) {
        if !self.preresolve_closed.load(std::sync::atomic::Ordering::Relaxed) {
            self.preresolve_closed.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Whether [`HostHeap::close_preresolve`] was called.
    pub(crate) fn preresolve_closed(&self) -> bool {
        self.preresolve_closed.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Re-opens this view heap to the background pre-resolve worker during a
    /// verified non-3D loading gap (`XIAOHU_PRERESOLVE_WORLD_GATE`). Must be
    /// called under `draw`'s `HEAP_PICKS` after [`Self::arm_preresolve_sync_pending`]
    /// and only when no foreground pass is active and at least
    /// `PRERESOLVE_WORLD_GATE_IDLE_FRAMES` frames have passed with no
    /// `heap_buffers` pass.
    pub(crate) fn reopen_preresolve(&self) {
        self.preresolve_closed.store(false, std::sync::atomic::Ordering::SeqCst);
    }

    /// Marks that a foreground pass must publish refreshes for pre-resolved
    /// slots before sibling recording threads may proceed past `WHOLE_PASS`
    /// (`XIAOHU_PRERESOLVE_WORLD_GATE`). Returns the previous flag value so a
    /// rejected Dekker re-arm check can cleanly revert its tentative store.
    pub(crate) fn arm_preresolve_sync_pending(&self) -> bool {
        self.preresolve_sync_pending.swap(true, std::sync::atomic::Ordering::SeqCst)
    }

    /// Clears [`Self::preresolve_sync_pending`] once the foreground pass has
    /// closed pre-resolve, published refreshes, and updated `COMPLETED`.
    pub(crate) fn clear_preresolve_sync_pending(&self) {
        if self.preresolve_sync_pending.load(std::sync::atomic::Ordering::Relaxed) {
            self.preresolve_sync_pending.store(false, std::sync::atomic::Ordering::Release);
        }
    }

    /// Whether a foreground pass still needs to synchronize sibling recorders
    /// behind pre-resolved slots (`XIAOHU_PRERESOLVE_WORLD_GATE`). Uses `SeqCst`
    /// to pair with [`Self::arm_preresolve_sync_pending`] and `HEAP_PASS_CLAIMED`
    /// in the Dekker handoff barrier.
    #[inline]
    pub(crate) fn preresolve_sync_pending(&self) -> bool {
        self.preresolve_sync_pending.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Direct reference to the `preresolve_sync_pending` atomic for
    /// `HeapPass::begin_tracked`'s Dekker check (`XIAOHU_PRERESOLVE_WORLD_GATE`).
    #[inline]
    pub(crate) fn preresolve_sync_flag(&self) -> &AtomicBool {
        &self.preresolve_sync_pending
    }

    /// Background-worker variant of [`HostHeap::mirror_heap_slot_batched`]
    /// (`XIAOHU_HEAP_PASS_PRERESOLVE`): must be called on the thread marked
    /// via `shadow::set_preresolve_worker_thread()`. Defers un-mirrored
    /// non-buffer views, texture holds, unbacked buffers, and open-write-lock
    /// buffer objects without touching `made[index]` or allocating loose
    /// windows, while fully materializing backed buffer views and nulling
    /// freed (`pool_free`) slots ahead of the frame pass.
    ///
    /// Deferred too: every slot once the heap is closed to the worker
    /// ([`HostHeap::close_preresolve`]), and a slot that does not show the
    /// copy found for its view. The second is a slot whose record is
    /// unchanged while the copy of its memory was replaced: this making
    /// (`Again::No`) leaves such a slot as it is, on the old copy. Handed
    /// back as resolved, `Picks` recorded the new copy for a slot that
    /// showed the old one, the change that named the slot was used up, and
    /// no pass looked at it again: it read a copy nothing refreshed, until
    /// the title wrote the slot. The foreground pick (`Again::Pick`)
    /// replaces the copy under admission or queues the rebind, and records
    /// what the slot shows.
    pub(crate) fn mirror_heap_slot_preresolve(
        &self,
        index: u32,
        handle: u64,
        batch: &mut HeapResolveBatch,
    ) -> PreResolveSlot {
        if self.preresolve_closed() {
            return PreResolveSlot::Deferred;
        }
        let mut pin = None;
        let (view, entry, prefound, deferred) = self.make_from_inner(
            index,
            handle,
            By::HeapPass,
            Again::No,
            true,
            true,
            true,
            true,
            Some(batch),
            &mut pin,
        );
        if deferred {
            let never = view.is_some_and(|view| {
                matches!(view, View::Unordered(..) | View::Placed(true, ..)) || !view.is_buffer()
            });
            return if never && crate::perf_flags::preresolve_aside() {
                PreResolveSlot::Never
            } else {
                PreResolveSlot::Deferred
            };
        }
        let Some(view) = view else {
            return PreResolveSlot::Resolved(HeapSlotMirrored {
                alive: false,
                entry: None,
                watched: None,
                #[cfg(feature = "diagnostics")]
                view: None,
            });
        };
        let watched = buffer_copy_watched_with(&view, prefound).map(|(found, watch)| {
            let copy = found.map(|((shadow, address, len), _)| {
                #[cfg(feature = "diagnostics")]
                if self.shows(index, &shadow.buffer) == Some(false) {
                    crate::draw::HEAP_VIEWS_ELSEWHERE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                (shadow.shared(), address, address + len)
            });
            (copy, watch)
        });
        // If a buffer view's shadow lookup returned `None` on the worker (for
        // example because the worker guard skipped an unbacked buffer or open
        // write lock), defer rather than recording `copy: None` in `Picks`.
        if view.is_buffer() && watched.as_ref().is_some_and(|(copy, _)| copy.is_none()) {
            return PreResolveSlot::Deferred;
        }
        // Never record a copy the slot does not show (above). Asked under
        // the slot's stripe, as every making of the slot publishes it.
        if let Some((Some((copy, ..)), _)) = &watched
            && !self.lock_stripe(index).shows(index, copy)
        {
            return PreResolveSlot::Deferred;
        }
        PreResolveSlot::Resolved(HeapSlotMirrored {
            alive: true,
            entry,
            watched,
            #[cfg(feature = "diagnostics")]
            view: Some(view),
        })
    }

    /// [`HostHeap::mirror_by`]; `again`: whether the record is taken for
    /// changed though it is not ([`Again`]).
    fn make_from(&self, index: u32, handle: u64, by: By, again: Again<'_>) -> Option<View> {
        self.make_from_inner(index, handle, by, again, false, true, false, false, None, &mut None).0
    }

    /// The record at `handle`, for a making of slot `index` on a thread that
    /// is not the one writing the record (`prev_made`: the slot's key, read
    /// under the stripe the caller holds). Where the slot is to become another
    /// than it is, its key is taken away first.
    ///
    /// The title writes a record and then asks the key, with no lock, whether
    /// the slot shows that record already ([`HostHeap::can_skip_same_write`],
    /// the head of [`HostHeap::make_from_inner`]). It lost a slot so: the slot
    /// shows A, and a making reads record B; the title writes A back, finds
    /// A's key and goes; the making writes B over it. The slot shows B while
    /// its record names A, and nothing makes it again but a draw that reads it
    /// through a table. With the key gone before the record is read, either
    /// the record read here is the title's A, or the title finds no key and
    /// waits for the stripe. (Each side stores before it loads: the title's
    /// write ends in a read-modify-write of its stripe, `super::writing`, this
    /// one in a fence; both, and the title's load of the key, are `SeqCst`.)
    #[inline]
    fn take_over(&self, index: u32, handle: u64, prev_made: u64) -> ([u32; 3], Option<TakenOver<'_>>) {
        let shown = |[tag, i, generation]: [u32; 3]| {
            tag == VIEW_TAG && u64::from(generation) << 32 | u64::from(i) == prev_made
        };
        let words = super::read_record::<3>(handle);
        if prev_made == 0 || prev_made == REMADE_AWAY || shown(words) || !crate::perf_flags::slot_take_over() {
            return (words, None);
        }
        let made = &self.made[index as usize];
        made.store(REMADE_AWAY, Relaxed);
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
        let taken = TakenOver { made, was: prev_made };
        let words = super::read_record::<3>(handle);
        let taken = (!shown(words)).then_some(taken);
        (words, taken)
    }

    /// Core implementation of [`HostHeap::mirror_by`] and [`HostHeap::mirror_heap_slot`].
    ///
    /// The record is read under the lock over `made` and judged under it
    /// to the end: a making that read it before the lock could make the
    /// slot from a record older than the one a making on another thread
    /// made it from meanwhile, and the layer's writes of a record the
    /// slot's own (`super::event_record`) are made under it.
    ///
    /// `made` keeps the key of the record each slot was last made from: 0
    /// for a slot null or left for later, [`REMADE_AWAY`] for one that
    /// shows a view made from its record although that record names
    /// another texture now (kept on it by a hold, `crate::texevents::hold`):
    /// any making of the record makes the slot, and a record of no view
    /// makes it null.
    ///
    /// `pin`: given what keeps the title's object of the view returned
    /// (`super::view_held`), for as long as the caller reads that view.
    #[allow(clippy::too_many_arguments)]
    fn make_from_inner(
        &self,
        index: u32,
        handle: u64,
        by: By,
        again: Again<'_>,
        capture_buffer: bool,
        need_view: bool,
        clear_made_if_null: bool,
        preresolve_only: bool,
        mut batch: Option<&mut HeapResolveBatch>,
        pin: &mut Option<crate::resource::Pinned>,
    ) -> (Option<View>, Option<u32>, Option<PrefoundBuffer>, bool) {
        let _zone = xiaohu_tracy::zone_fine!("views: mirror a title slot");
        let for_draw = matches!(by, By::Draw | By::HeapPass);
        if !self.sampler && by == By::Write {
            record_title_view_write(index, self.count);
        }
        // Diagnostics: the title slots device calls write (they must lie
        // below the host's own regions).
        #[cfg(feature = "diagnostics")]
        if !for_draw {
            use std::sync::atomic::Ordering::Relaxed;
            DEVICE_WRITES[0].fetch_max(u64::from(index) + 1, Relaxed);
            if index >= self.count {
                DEVICE_WRITES[1].fetch_add(1, Relaxed);
            }
        }
        if index >= self.count {
            // Diagnostic (NVIDIA heap cap): the highest title slot past the
            // host heap seen so far.
            static HIGHEST: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if HIGHEST.fetch_max(index, std::sync::atomic::Ordering::Relaxed) < index {
                tracing::warn!(
                    index,
                    count = self.count,
                    for_draw,
                    "host view heap: a title slot past its end, not made"
                );
            }
            return (None, None, None, false);
        }
        let mirror_fast = crate::perf_flags::desc_mirror_fast();
        // Lock-free unchanged-slot fast path (`XIAOHU_DESC_MIRROR_FAST`):
        // when the slot already holds a completed descriptor for this exact
        // live record (`made[index]` is cleared to 0 before mutation and stored
        // `Release` only after descriptor + shift + keep finish), skip taking
        // `made_locks`. Disabled under `diagnostics` for `for_draw` so
        // `drawstat::LOOKED` stays exact.
        if mirror_fast && matches!(again, Again::No) && !(cfg!(feature = "diagnostics") && for_draw) {
            let prev_made = self.made[index as usize].load(std::sync::atomic::Ordering::Acquire);
            if prev_made != 0 {
                let [tag, i, generation] = super::read_record::<3>(handle);
                let key = u64::from(generation) << 32 | u64::from(i);
                // The key is asked again behind the record: a making may have
                // taken it (`HostHeap::take_over`) between the two reads, with
                // the title putting this record back meanwhile.
                if tag == VIEW_TAG
                    && key == prev_made
                    && self.made[index as usize].load(std::sync::atomic::Ordering::SeqCst) == key
                {
                    let entry = (generation >> super::KIND_SHIFT == 0).then_some(i);
                    if for_draw {
                        let stores = by == By::HeapPass || crate::draw::shader_stores();
                        if !need_view {
                            if !stores && super::view_generation_alive(i, generation) {
                                return (None, entry, None, false);
                            }
                        } else if let Some((view, held)) = super::view_held(i, generation)
                            && !(stores && matches!(view, View::Unordered(..) | View::Placed(true, ..)))
                        {
                            *pin = held;
                            return (Some(view), entry, None, false);
                        }
                    } else if !need_view
                        && crate::perf_flags::fast_view_copy() == crate::perf_flags::SwitchMode::On
                        && crate::texevents::holding_count() == 0
                        && super::view_generation_alive(i, generation)
                    {
                        return (None, entry, None, false);
                    }
                }
            }
        }
        if by == By::Ahead {
            return (self.make_ahead(index, handle), None, None, false);
        }
        let mut installed = self.lock_stripe_for(index, for_draw);
        // The background worker, after the heap's first foreground pass
        // began: it makes nothing ([`HostHeap::close_preresolve`]).
        if preresolve_only && self.preresolve_closed() {
            return (None, None, None, true);
        }
        let prev_made = self.made[index as usize].load(std::sync::atomic::Ordering::Relaxed);
        // (The title's own write needs none of it: the thread that wrote the
        // record is this one. `_taken` goes before the stripe does.)
        let ([tag, i, generation], _taken) = if by == By::Write && !matches!(again, Again::Apart) {
            (super::read_record::<3>(handle), None)
        } else {
            self.take_over(index, handle, prev_made)
        };
        let entry = (tag == VIEW_TAG && generation >> super::KIND_SHIFT == 0).then_some(i);
        // Generations start at 1, so a made slot's key is never 0.
        let key = u64::from(generation) << 32 | u64::from(i);
        // Fast path (`XIAOHU_FAST_VIEW_COPY`): when the caller discards the
        // returned `View`, `matches!(again, Again::No)`, and `prev_made == key != 0`, check the
        // lock-free generation mirror instead of locking `VIEWS` in `view_at`.
        let copy_mode = crate::perf_flags::fast_view_copy();
        if !need_view
            && !(for_draw && (by == By::HeapPass || crate::draw::shader_stores()))
            && matches!(again, Again::No)
            && copy_mode != crate::perf_flags::SwitchMode::Off
            && tag == VIEW_TAG
            && key != 0
            && prev_made == key
        {
            let alive = super::view_generation_alive(i, generation);
            if copy_mode == crate::perf_flags::SwitchMode::On && alive {
                if !for_draw && crate::texevents::holding_count() > 0 {
                    crate::texevents::record_as_made(handle);
                }
                return (None, entry, None, false);
            }
            if copy_mode == crate::perf_flags::SwitchMode::Verify {
                let actual = view_at(i, generation);
                if alive == actual.is_some() {
                    crate::indirect_prof::note_ok(crate::indirect_prof::VerifySwitch::FastViewCopy);
                } else {
                    crate::indirect_prof::note_diff(
                        crate::indirect_prof::VerifySwitch::FastViewCopy,
                        format_args!(
                            "view_generation_alive mismatch: i={i} gen={generation:#x} alive={alive} actual={}",
                            actual.is_some()
                        ),
                    );
                }
            }
        }
        let mut view = (tag == VIEW_TAG).then(|| super::view_held(i, generation)).flatten().map(|(view, held)| {
            *pin = held;
            view
        });
        let placed_pass = matches!(again, Again::Placed(..));
        if let Again::Placed(heaps, _) = again {
            // (Asked under the lock: the slot may have been made again, by
            // the title's write or a draw, since it was found.)
            if self.lets_go(index, prev_made == key, view.as_ref(), heaps).is_none() {
                return (None, None, None, false);
            }
            // No slot is made here of a record that names a texture of the
            // title's ([`names_title_texture`]): the title may release it on
            // another thread meanwhile, which a draw that reads the slot
            // rules out and this pass does not. The slot is made null and
            // left, as one not made yet, for what reads it next.
            view = view.filter(|view| !names_title_texture(view));
        }
        // (The pass after a replaced pool: no draw or write of the title's
        // stands behind it, so what it says names no object of the title's.)
        #[cfg(feature = "diagnostics")]
        let pass = placed_pass;
        let force = matches!(again, Again::Yes | Again::Apart | Again::Placed(..));
        let mut selected = None;
        // A submission holds no title object alive. Revalidate the key under
        // the stripe and use the captured address for object-backed views.
        // Placed views can have a different padded extent since recording.
        #[cfg(feature = "diagnostics")]
        let pending_rebind = matches!(again, Again::Rebind(..));
        if let Again::Rebind(pending, _) = again {
            if key != pending.key || prev_made != key || self.buffer_slot_held(index) {
                return (None, None, None, false);
            }
            let Some(v) = view.and_then(|v| pending.for_submit(v)) else {
                return (None, None, None, false);
            };
            view = Some(v);
        }
        let (mut pick, fresh) = match again {
            Again::Pick(out) => (Some(out), None),
            other => (None, other.batch(by)),
        };
        let drain_watch = if fresh.is_some() {
            view.as_ref().and_then(buffer_watch)
        } else {
            None
        };
        // A selected copy bypasses the lookup in make_with, and a matching
        // installed slot can bypass descriptor creation altogether.
        // Computed heap indices have no per-stage table walk. Their pass
        // (`Again::Pick` or `By::HeapPass`) must prepare for stores because
        // later stages share the selection.
        let stores = pick.is_some() || by == By::HeapPass || (for_draw && crate::draw::shader_stores());
        let writable = stores && matches!(view, Some(View::Unordered(..) | View::Placed(true, ..)));
        // The background pre-resolve worker never evicts uploaded buffer objects
        // (which may have open write locks) and never publishes an uploaded copy
        // for a writable buffer UAV; defer it to the foreground pass.
        if preresolve_only && writable && view.as_ref().is_some_and(View::is_buffer) {
            return (view, None, None, true);
        }
        let find_slot = |base, width| {
            resolve_buffer_slot(None, base, width, writable, crate::shadow::find)
        };
        // A table outside the bound heap uses the title slot directly.
        // An unchanged record may still show the upload from a prior read.
        if writable && pick.is_none() && prev_made == key
            && let Some((base, width)) = view.as_ref().and_then(|v| buffer_extent_with_range(v, None))
        {
            let wanted = find_slot(base, width);
            if !force && installed.current(index, key, wanted.as_ref()) {
                return (view, entry, None, false);
            }
            selected = Some(((base, width), wanted));
        }
        if let Some((base, width)) = drain_watch.and_then(|w| w.extent) {
            let wanted = find_slot(base, width);
            if !placed_pass && installed.current(index, key, wanted.as_ref()) {
                return (view, entry, None, false);
            }
            selected = Some(((base, width), wanted));
        }
        let mut replacement = None;
        // A placed create forces a remake even for the same record. Its
        // normal write path would install a null until the next draw. Keep
        // the live slot instead and report the write to the next pass.
        // Lock order: making stripe, then admission or the changed set.
        if force && by == By::Write && prev_made == key && view.is_some() && self.is_buffer_bit(index) {
            replacement = self.buffer_users.try_replace(0);
            if (replacement.is_none() || installed.refused.contains_key(&index))
                && let Some(watch @ BufferWatch { extent: Some((base, width)), .. }) = view.as_ref().and_then(buffer_watch)
            {
                let wanted = find_slot(base, width);
                if installed.refused(index, key, wanted.as_ref().map(Arc::as_ptr)) {
                    return (view, entry, None, false);
                }
                if replacement.is_none() && installed.shown.get(&index).map(Arc::as_ptr) != wanted.as_ref().map(Arc::as_ptr) {
                    self.buffer_users.queue(index, Pending { key, watch }, &HAS_PENDING_REBINDS);
                }
            }
            if replacement.is_none() {
                self.changed
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(index, Some(by), self.trace_pass_sources);
                return (view, entry, None, false);
            }
        }
        if let Some(out) = pick.as_deref_mut() {
            if self.buffer_slot_held(index) {
                out.held = true;
                return (None, None, None, false);
            }
            out.entry = super::entry_of([tag, i, generation]);
            out.watch = view.as_ref().and_then(buffer_watch);
            if prev_made == key && let Some(watch @ BufferWatch { extent: Some((base, width)), .. }) = out.watch {
                // A table bind may have made this slot before the very first
                // pass. Compare against what was installed, never a prior pass.
                let wanted = find_slot(base, width);
                // Lock order: making stripe, then the short admission lock.
                match self.buffer_users.pick(&mut installed, index, Pending { key, watch }, wanted, &HAS_PENDING_REBINDS) {
                    Selection::Keep { shadow, retry } => {
                        out.shadow = shadow;
                        out.retry = retry;
                        return (view, entry, None, false);
                    }
                    Selection::Replace(permit, wanted) => {
                        replacement = Some(permit);
                        selected = Some(((base, width), wanted));
                    }
                }
            }
        }
        let backing = selected.is_some() && !placed_pass;
        let again = force || backing;
        // Keep admission closed through every return path, including nulls.
        let _replacement = replacement;
        // A buffer view slot the title freed keeps what it shows, and its
        // stride, until the title's pool has it back, for the lists that may
        // pick it by an index from before the free
        // ([`HostHeap::buffer_slot_freeing`]; made null after the hold ends).
        // The pass after a replaced alias pool still lets go of the pool's
        // memory. (A record that still names the view, read between the
        // hold and the clearing of its tag, is made as it is.)
        if view.is_none() && !placed_pass && self.buffer_slot_held(index) {
            return (None, None, None, false);
        }
        // A slot the title freed while it showed a texture of
        // `crate::texevents`' registry keeps showing it until the title's
        // pool has it back, for the lists that may pick it by an index from
        // before the free (`crate::texevents::freed_held`; made null then
        // by `crate::slotfree`). Asked only of a making that would change
        // the slot.
        let current = if view.is_some() { key } else { 0 };
        if (again || prev_made != current)
            && crate::texevents::freed_held(handle, view.as_ref(), for_draw)
        {
            if let Some(out) = pick {
                out.held = true;
            }
            return (view, entry, None, preresolve_only);
        }
        let Some(view) = view else {
            // Not a view of ours (never written, or of a resource the
            // title released): nothing to read.
            if prev_made != 0 {
                #[cfg(feature = "diagnostics")]
                {
                    let buffer = self.buffers.lock().unwrap_or_else(|e| e.into_inner()).slots.contains(&index);
                    let was = prev_made;
                    let what = || match view_at(was as u32, (was >> 32) as u32) {
                        _ if was == REMADE_AWAY => "a record that named another texture since".to_string(),
                        // The title makes views of no resource (null views): nothing to describe.
                        Some(View::Shader(0, _)) | Some(View::Unordered(0, _, _)) => {
                            "a view of no resource (a null view of the title's)".to_string()
                        }
                        // (A view in the table is of a resource the title has not released;
                        // it may release it under the pass, which does not look at it.)
                        Some(View::Shader(..)) | Some(View::Unordered(..)) if pass => "a view of an object".to_string(),
                        Some(View::Shader(r, _)) | Some(View::Unordered(r, _, _)) => {
                            format!("a view of an object, {}", crate::resource::shape(r as crate::object::This))
                        }
                        Some(View::Placed(_, resource, _)) => format!(
                            "a placed view: resource dimension {} {}x{} format {}",
                            resource[0], resource[4], resource[6], resource[8]
                        ),
                        Some(_) => "a view of another kind".to_string(),
                        None => "a view that has ended".to_string(),
                    };
                    let showed = crate::slotfree::nulled(handle, buffer, what, || {
                        let kept =
                            self.kept.get(index as usize).is_some_and(|k| k.lock().unwrap_or_else(|e| e.into_inner()).is_some());
                        let from = match view_at(was as u32, (was >> 32) as u32) {
                            _ if was == REMADE_AWAY => "a record that named another texture since".to_string(),
                            Some(View::Placed(buffer, resource, desc)) => {
                                let at = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                                format!(
                                    "a placed view (buffer {buffer}, resource dimension {}, view dimension {}) at {at:#x}, \
                                     a mip handle {}",
                                    resource[0],
                                    desc[1],
                                    crate::mips::is_handle(at)
                                )
                            }
                            Some(View::Shader(_, desc)) => {
                                format!("a view of an object, view dimension {:?}", desc.map(|d| d[1]))
                            }
                            Some(_) => "a view of another kind".to_string(),
                            None => "a view that has ended".to_string(),
                        };
                        format!(
                            "by {by:?}{}, made from {from}; a host resource kept {kept}; its null reason before {}",
                            if again { " (made again)" } else { "" },
                            self.null_why(index)
                        )
                    });
                    // The texture the slot lets go of with this null
                    // (`crate::host::let_go_at_null`).
                    let kept = self
                        .kept
                        .get(index as usize)
                        .and_then(|k| k.lock().unwrap_or_else(|e| e.into_inner()).clone());
                    if let (Some(showed), Some(texture)) = (showed, kept) {
                        crate::host::let_go_at_null(&texture, index, handle, &showed, || {
                            use windows::core::Interface;
                            sibling_slots(self.kept.as_slice(), index, |kept| kept.as_raw() == texture.as_raw())
                        });
                    }
                }
                self.made[index as usize].store(0, std::sync::atomic::Ordering::Release);
                self.mark_slot_freed(index);
                self.null_kind[index as usize].store(
                    if self.sampler { NULL_KIND_OTHER } else { NULL_KIND_DEFAULT_SRV },
                    std::sync::atomic::Ordering::Relaxed,
                );
                self.make_null_with_batch(index, batch.as_deref_mut());
                self.buffer_users.publish(&mut installed, index, None, fresh, None);
                self.note_buffer_with_batch(index, None, by, prev_made, batch.as_deref_mut());
                crate::texevents::not_shown(handle);
            } else if for_draw {
                // Left for later and stale since: out of the sets and the stride table.
                self.note_buffer_with_batch(index, None, by, prev_made, batch.as_deref_mut());
            } else {
                // (A slot made null meanwhile whose record names no view now:
                // a hold of it is over; the title's write ends it, not a bind.)
                crate::texevents::not_held(handle);
            }
            return (None, None, None, false);
        };
        let mut prefound = None;
        if !again && prev_made == key {
            // The title wrote back the view the slot shows: a hold of the
            // slot for another record is over.
            if !for_draw {
                crate::texevents::record_as_made(handle);
            }
        } else {
            // A record of `crate::texevents` whose texture's copy may not
            // have run before a list that reads this slot: the slot keeps
            // showing the same texture at its old levels until it has
            // (`crate::texevents::hold`; made then by the drain).
            let is_buffer = if mirror_fast || preresolve_only { view.is_buffer() } else { false };
            if preresolve_only && !is_buffer {
                return (Some(view), None, None, true);
            }
            let event = if mirror_fast && is_buffer {
                false
            } else {
                crate::texevents::takes(&view)
            };
            let mut making = None;
            // (What the registry had for the record when that was decided:
            // the slot is made of it.)
            let mut judged = None;
            if event {
                match crate::texevents::hold(handle, key, &view, by) {
                    crate::texevents::Hold::Leave => return (None, None, None, false),
                    crate::texevents::Hold::Keep => {
                        // Made again and kept: the slot shows what it was
                        // made of from this record, which names another
                        // texture now; the making that ends the hold makes
                        // it ([`REMADE_AWAY`]).
                        if again && prev_made == key {
                            self.made[index as usize].store(REMADE_AWAY, std::sync::atomic::Ordering::Release);
                            #[cfg(feature = "diagnostics")]
                            super::RECORDS[super::REMADE_KEPT].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                        return (Some(view), entry, None, false);
                    }
                    crate::texevents::Hold::Make(m, found) => (making, judged) = (m, Some(found)),
                }
            } else {
                // A record that is not the registry's (a buffer view, a
                // structure view, another texture's): the slot shows no
                // texture of the registry from here on, and a hold of it
                // is over. (A buffer view in a slot made from nothing, as
                // buffer views written are, showed no texture: the registry
                // is not asked.)
                let buf = if mirror_fast { is_buffer } else { view.is_buffer() };
                if buf && prev_made == 0 {
                    crate::texevents::not_held(handle);
                } else {
                    crate::texevents::not_shown(handle);
                }
            }
            // A rebind changes neither membership nor stride. Reporting it
            // as a title write would bypass stale-slot deferral next pass.
            let stride_word = if !backing {
                self.note_buffer_with_batch(index, Some(&view), by, prev_made, batch.as_deref_mut())
            } else {
                view_stride_word(&view)
            };
            // A view of a texture object that has no host copy yet waits
            // for it, as buffer views wait for a draw: the slot is made
            // when the texture gets its copy (`super::make_waiting`), or
            // here when a draw reads the slot through a table. One the
            // title fills and has stated written does not wait: the copy
            // is made here, and its making queues its fill from the
            // statement ahead of the next submission's lists
            // (`crate::texevents` `object_made`); until then the copy holds
            // the zeros a null slot reads. Not inside a submission's drain,
            // whose lists that fill would be sent behind: there the slot
            // waits and the next submission makes copy and slot
            // (`super::stated_late`).
            let waiting = if for_draw || (mirror_fast && is_buffer) {
                None
            } else {
                view.waiting_texture()
            };
            let waiting = waiting.filter(|&texture| {
                let object = texture as crate::object::This;
                if !crate::resource::title_fills(object) || !crate::texevents::object_told(object) {
                    return true;
                }
                if by == By::Drain {
                    super::stated_late(texture);
                }
                #[cfg(feature = "diagnostics")]
                super::MAKINGS[if by == By::Drain { super::COPY_LEFT_BY_DRAIN } else { super::COPY_AT_WRITE }]
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                by == By::Drain
            });
            if let Some(texture) = waiting {
                super::wait_for(texture, handle);
                // A statement recorded between the question above and the
                // slot's waiting found no slot to make the copy for
                // (`crate::texevents` `feed`): asked again now that the
                // slot waits, and the next submission makes the copy.
                let object = texture as crate::object::This;
                if by != By::Drain && crate::resource::title_fills(object) && crate::texevents::object_told(object) {
                    super::stated_late(texture);
                }
            }
            let is_buf = if mirror_fast { is_buffer } else { view.is_buffer() };
            let later = !for_draw && drain_watch.is_none() && (is_buf || waiting.is_some());
            if mirror_fast {
                // Invalidate while mutating so lock-free readers never observe a
                // half-written slot; published `Release` after `set_shift` + `keep`.
                if prev_made != 0 {
                    self.made[index as usize].store(0, std::sync::atomic::Ordering::Release);
                }
            } else if !clear_made_if_null {
                self.made[index as usize].store(if later { 0 } else { key }, std::sync::atomic::Ordering::Relaxed);
            }
            #[cfg(feature = "diagnostics")]
            let _making = for_draw.then(|| {
                drawstat::add(drawstat::MADE_BUFFERS, u64::from(is_buf));
                drawstat::span(drawstat::MADE, drawstat::MADE_T)
            });
            #[cfg(feature = "diagnostics")]
            {
                use crate::nullviews as n;
                n::clear();
                n::path(if for_draw { n::PATH_DRAW } else { n::PATH_WRITTEN });
            }
            // With the bytes a raw buffer view begins early by.
            let mut event_unshown = false;
            let mut shown = None;
            let mut failure = None;
            let kept = if later {
                None
            } else if let Some(title) = super::structure_address(&view) {
                // A structure view: the host top level at its address
                // (`crate::rt`, programs that pick it from the heap), its
                // shift the mark those programs trace only a slot with.
                crate::rt::show(handle, title, self.cpu(index))
                    .map(|k| (Some(k), xiaohu_shader::emit::SHIFT_STRUCTURE))
            } else if let Some(found) = judged {
                // A placed texture of the registry (every such record was
                // judged above): the texture `crate::texevents::hold` found
                // for it, under which it noted the slot in the same step,
                // so a mip handle's exchange or a release after the
                // judgement finds the slot and acts on it once this making
                // lets the lock go.
                let event = make_event_found(self.cpu(index), found.take(), true);
                match (&event, making) {
                    // No entry for it yet: the slot reads null and is not
                    // counted made, so the record's event, which writes
                    // the same words, makes it. (Or the texture could not
                    // be shown.) It shows nothing of the registry.
                    (None, _) => {
                        event_unshown = true;
                        self.made[index as usize].store(0, std::sync::atomic::Ordering::Relaxed);
                        crate::texevents::unshown(handle);
                    }
                    (Some(_), Some(m)) => crate::texevents::slot_made(m),
                    (Some(_), None) => {}
                }
                event.map(|(kept, _)| (kept, 0))
            } else if !self.sampler && sampler_in_views(&view, "a title slot mirrored") {
                None
            } else {
                if self.sampler && let View::ConsoleSampler(words) = &view {
                    crate::sampler::note_point_slot(words, index);
                }
                let extent = drain_watch.or_else(|| pick.as_ref()?.watch).and_then(|w| w.extent);
                let (made, found_buf) = make_with_buffer_ext(
                    &view,
                    self.cpu(index),
                    extent,
                    capture_buffer,
                    &mut failure,
                    |address, len, unordered| {
                        let preselected = selected.map(|(ext, w)| (ext, w.map(crate::shadow::Found::Shared)));
                        let shadow = resolve_buffer_slot(
                            preselected,
                            address,
                            len,
                            unordered && stores,
                            find_buffer,
                        )?;
                        shown = Some(Arc::clone(&shadow));
                        Some(shadow)
                    },
                );
                prefound = found_buf;
                made
            };
            let mut skip_keep_none = false;
            if kept.is_none() && !self.sampler {
                let wanted = null_kind_for(&view);
                if crate::perf_flags::opt_view_mirror()
                    && prev_made == 0
                    && wanted != NULL_KIND_OTHER
                    && self.null_kind[index as usize].load(std::sync::atomic::Ordering::Relaxed) == wanted
                {
                    skip_keep_none = true;
                } else {
                    null_for_with_slot(&view, self.cpu(index), Some(self.classify_standin_slot(index)));
                    self.null_kind[index as usize].store(wanted, std::sync::atomic::Ordering::Relaxed);
                }
            } else if kept.is_some() {
                self.null_kind[index as usize].store(NULL_KIND_OTHER, std::sync::atomic::Ordering::Relaxed);
                if !self.sampler && !is_buf && kept.as_ref().is_some_and(|(r, _)| r.is_some()) {
                    self.note_real_shown(index);
                }
            }
            // A shader view the title placed at an object's memory, made
            // at its write.
            #[cfg(feature = "diagnostics")]
            if by == By::Write && !event && matches!(&view, View::Placed(false, resource, _) if resource[0] != 1) {
                use std::sync::atomic::Ordering::Relaxed;
                super::MAKINGS[super::PLACED_AT_WRITE].fetch_add(1, Relaxed);
                if kept.is_none() {
                    super::MAKINGS[super::PLACED_AT_WRITE_NULL].fetch_add(1, Relaxed);
                }
            }
            let shift_stride = if mirror_fast {
                stride_word
            } else {
                view_stride_word(&view)
            };
            let shift = shift_for_stride(kept.as_ref().map_or(0, |k| k.1), shift_stride);
            self.set_shift(index, shift);
            let kept_res = kept.and_then(|k| k.0);
            let has_kept = kept_res.is_some();
            // A title slot keeps why it reads nothing for the draws that
            // read it later; a texture not copied yet is copied by then.
            #[cfg(feature = "diagnostics")]
            self.set_null_why(index, Some(crate::nullviews::last()).filter(|&w| w != crate::nullviews::NOT_FILLED).unwrap_or(0));
            // A null slot shows no copy. Only a validation failure is stable
            // for this record and backing. Another slot may place the alias
            // before the next pass, without any change to the registry.
            let refused = match failure {
                Some(BufferFailure::Refused) => shown.take(),
                Some(BufferFailure::Retry) => {
                    shown = None;
                    if let Some(out) = pick.as_deref_mut() {
                        out.retry = true;
                    } else if let Some(watch) = drain_watch {
                        // A repeated submission need not record another draw.
                        // Retry under the next drain, without reporting a title write.
                        self.buffer_users.queue(index, Pending { key, watch }, &HAS_PENDING_REBINDS);
                    }
                    None
                }
                None => None,
            };
            if !skip_keep_none {
                self.keep_with_batch(index, kept_res, batch.as_deref_mut());
            }
            if clear_made_if_null {
                self.made[index as usize].store(
                    retired_remake_made_value(later, has_kept, key),
                    std::sync::atomic::Ordering::Release,
                );
            } else if mirror_fast {
                let final_made = if later || event_unshown { 0 } else { key };
                self.made[index as usize].store(final_made, std::sync::atomic::Ordering::Release);
            }
            if preresolve_only && !has_kept {
                // The slot shows the copy it showed before no more. Kept
                // noted, that copy and its memory stayed until the title wrote
                // a buffer view here again: a slot freed next is found null,
                // which nothing is made of.
                self.buffer_users.publish(&mut installed, index, None, None, None);
                return (None, None, None, true);
            }
            // Publish only after the actual make (including null/refusal).
            // A change during the make is in the next pass's event interval.
            if let Some(out) = pick {
                out.shadow = shown.clone();
            }
            let read = drain_watch.and_then(|watch| {
                let shadow = shown.as_ref()?;
                watch.checked_read(|address| shadow.offset_in(address))
            });
            self.buffer_users.publish(&mut installed, index, shown, fresh, read);
            if let Some(copy) = refused {
                installed.refused.insert(index, (key, Arc::downgrade(&copy)));
                #[cfg(feature = "diagnostics")]
                if pending_rebind {
                    drawstat::add(drawstat::REBIND_REFUSED, 1);
                }
            }
        }
        (Some(view), entry, prefound, false)
    }

    /// Whether host slot `index` shows `buffer`; `None` if it shows no
    /// resource (diagnostics: a buffer view's slot must show the host copy
    /// that is brought up to date for it).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn shows(&self, index: u32, buffer: &ID3D12Resource) -> Option<bool> {
        let kept = self.kept.get(index as usize)?.lock().unwrap_or_else(|e| e.into_inner());
        let shown = kept.as_ref()?;
        Some(windows::core::Interface::as_raw(shown) == windows::core::Interface::as_raw(buffer))
    }

    pub(super) fn wait_ahead(&self, wait: WaitAhead) {
        match wait {
            WaitAhead::Slot(index) => self.ahead_slot.wait_not(index),
            WaitAhead::Idle => self.ahead_slot.wait_idle(),
        }
    }

    /// Phase 1 of `By::Ahead` for the slot-upkeep worker: called while
    /// `SHADER_HEAPS` (read) pins the source descriptor memory. Acquires the
    /// slot's stripe, reads the record, reserves [`AheadSlot`], judges under
    /// `texevents::hold`, and releases the stripe before returning so the
    /// caller can drop `SHADER_HEAPS` prior to Phase 2 D3D12 work (or any wait).
    pub(super) fn begin_make_ahead(self: &Arc<Self>, index: u32, handle: u64) -> BeginAhead {
        if self.sampler || index >= self.count {
            return BeginAhead::Skip;
        }
        let installed = self.made_locks[self.stripes.at(index)]
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.ahead_slot.is_reserved(index) {
            drop(installed);
            return BeginAhead::Wait(Arc::clone(self), WaitAhead::Slot(index));
        }
        let prev_made = self.made[index as usize].load(std::sync::atomic::Ordering::Relaxed);
        let [tag, i, generation] = super::read_record::<3>(handle);
        let key = u64::from(generation) << 32 | u64::from(i);
        let Some(view) = (tag == VIEW_TAG).then(|| view_at(i, generation)).flatten() else {
            return BeginAhead::Skip;
        };
        if prev_made == key || self.buffer_slot_held(index) || !crate::texevents::takes(&view) {
            return BeginAhead::Skip;
        }
        if !self.ahead_slot.try_reserve_raw(index) {
            drop(installed);
            return BeginAhead::Wait(Arc::clone(self), WaitAhead::Idle);
        }
        let guard = ArcAheadGuard { host: Arc::clone(self), index };
        let (words, taken) = self.take_over(index, handle, prev_made);
        if words != [tag, i, generation] {
            // Written again meanwhile: that write has the slot made.
            return BeginAhead::Skip;
        }
        let (making, found) = match crate::texevents::hold(handle, key, &view, By::Ahead) {
            crate::texevents::Hold::Leave | crate::texevents::Hold::Keep => return BeginAhead::Skip,
            crate::texevents::Hold::Make(m, found) => (m, found),
        };
        let Ok((hosted, words)) = found.take() else {
            crate::texevents::unshown(handle);
            return BeginAhead::Skip;
        };
        // `ready_ahead` already verified `hosted.made().is_some()`, so no
        // resource creation runs here.
        let Some(texture) = hosted.made().cloned() else {
            crate::texevents::unshown(handle);
            return BeginAhead::Skip;
        };
        // (The slot has no key until `finish_make_ahead` has written it.)
        std::mem::forget(taken);
        drop(installed);
        BeginAhead::Ready(AheadMake {
            guard,
            handle,
            prev_made,
            key,
            view,
            making,
            hosted,
            texture,
            words,
        })
    }

    /// Off-lock `By::Ahead` path for direct `HostHeap` callers (e.g. tests whose
    /// source memory is pinned by the caller): shares Phase 2/3 with
    /// [`HostHeap::begin_make_ahead`].
    fn make_ahead(&self, index: u32, handle: u64) -> Option<View> {
        if self.sampler || index >= self.count {
            return None;
        }
        let (prev_made, key, view, making, hosted, texture, words, guard) = loop {
            let installed = self.lock_stripe(index);
            let prev_made = self.made[index as usize].load(std::sync::atomic::Ordering::Relaxed);
            let [tag, i, generation] = super::read_record::<3>(handle);
            let key = u64::from(generation) << 32 | u64::from(i);
            let view = (tag == VIEW_TAG).then(|| view_at(i, generation)).flatten()?;
            if prev_made == key || self.buffer_slot_held(index) || !crate::texevents::takes(&view) {
                return None;
            }
            let Some(guard) = self.ahead_slot.try_reserve(index) else {
                drop(installed);
                self.ahead_slot.wait_idle();
                continue;
            };
            let (record, taken) = self.take_over(index, handle, prev_made);
            if record != [tag, i, generation] {
                return None;
            }
            let (making, found) = match crate::texevents::hold(handle, key, &view, By::Ahead) {
                crate::texevents::Hold::Leave | crate::texevents::Hold::Keep => return None,
                crate::texevents::Hold::Make(m, found) => (m, found),
            };
            let Ok((hosted, words)) = found.take() else {
                crate::texevents::unshown(handle);
                return None;
            };
            // `ready_ahead` already verified `hosted.made().is_some()`, so no
            // resource creation runs here.
            let Some(texture) = hosted.made().cloned() else {
                crate::texevents::unshown(handle);
                return None;
            };
            std::mem::forget(taken);
            drop(installed);
            break (prev_made, key, view, making, hosted, texture, words, guard);
        };

        let result = self.finish_make_ahead(index, handle, prev_made, key, view, making, hosted, texture, words);
        drop(guard);
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_make_ahead(
        &self,
        index: u32,
        handle: u64,
        prev_made: u64,
        key: u64,
        view: View,
        making: Option<crate::texevents::Making>,
        hosted: Arc<crate::texevents::Hosted>,
        texture: ID3D12Resource,
        words: [u32; 10],
    ) -> Option<View> {
        // No `SHADER_HEAPS` or `made_locks` lock is held across the D3D12 calls,
        // and `handle` is never dereferenced past Phase 1.
        #[cfg(test)]
        self.ahead_slot.fire_hook(index);
        #[cfg(feature = "diagnostics")]
        {
            use crate::nullviews as n;
            n::clear();
            n::path(n::PATH_WRITTEN);
        }
        let kept = make_event_texture(self.cpu(index), &hosted, &texture, &words, true);
        let wanted_null = null_kind_for(&view);
        let skip_keep_none = kept.is_none()
            && crate::perf_flags::opt_view_mirror()
            && prev_made == 0
            && wanted_null != NULL_KIND_OTHER
            && self.null_kind[index as usize].load(std::sync::atomic::Ordering::Relaxed) == wanted_null;
        if kept.is_none() && !skip_keep_none {
            null_for(&view, self.cpu(index));
        }

        // Re-acquire only the stripe briefly to publish; `AheadSlot` still
        // excludes any concurrent operation on `index`.
        {
            let mut installed = self.made_locks[self.stripes.at(index)]
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            debug_assert!([prev_made, REMADE_AWAY].contains(&self.made[index as usize].load(Relaxed)));
            self.note_buffer(index, Some(&view), By::Ahead, prev_made);
            // The slot's key goes in last: who finds it takes no lock.
            let made = if kept.is_some() { key } else { 0 };
            match (&kept, making) {
                (None, _) => {
                    if !skip_keep_none {
                        self.null_kind[index as usize].store(wanted_null, std::sync::atomic::Ordering::Relaxed);
                    }
                    crate::texevents::unshown(handle);
                }
                (Some(_), Some(m)) => {
                    self.null_kind[index as usize].store(NULL_KIND_OTHER, std::sync::atomic::Ordering::Relaxed);
                    crate::texevents::slot_made(m);
                }
                (Some(_), None) => {
                    self.null_kind[index as usize].store(NULL_KIND_OTHER, std::sync::atomic::Ordering::Relaxed);
                }
            }
            let shift = shift_for_stride(0, view_stride_word(&view));
            self.set_shift(index, shift);
            #[cfg(feature = "diagnostics")]
            self.set_null_why(index, Some(crate::nullviews::last()).filter(|&w| w != crate::nullviews::NOT_FILLED).unwrap_or(0));
            if !skip_keep_none {
                self.keep(index, kept.flatten());
            }
            self.buffer_users.publish(&mut installed, index, None, None, None);
            self.made[index as usize].store(made, Release);
        }
        Some(view)
    }

    /// Phase 1 of the off-lock worker path for a freed slot about to return to
    /// the title's pool (`crate::slotfree::send_landed`): called while
    /// `SHADER_HEAPS` (read) pins the source descriptor memory.
    pub(super) fn begin_clear_returning_ahead(self: &Arc<Self>, index: u32, handle: u64) -> BeginReturning {
        if index >= self.count {
            return BeginReturning::Done;
        }
        let installed = self.made_locks[self.stripes.at(index)]
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.ahead_slot.is_reserved(index) {
            drop(installed);
            return BeginReturning::Wait(Arc::clone(self), WaitAhead::Slot(index));
        }
        let prev_made = self.made[index as usize].load(std::sync::atomic::Ordering::Relaxed);
        let [tag, i, generation] = super::read_record::<3>(handle);
        let view = (tag == VIEW_TAG).then(|| view_at(i, generation)).flatten();
        if view.is_some() {
            drop(installed);
            return match self.begin_make_ahead(index, handle) {
                BeginAhead::Skip => BeginReturning::Done,
                BeginAhead::Wait(host, wait) => BeginReturning::Wait(host, wait),
                BeginAhead::Ready(work) => BeginReturning::MakeAhead(work),
            };
        }
        if self.buffer_slot_held(index) {
            return BeginReturning::Done;
        }
        if prev_made == 0 {
            crate::texevents::not_held(handle);
            return BeginReturning::Done;
        }
        if !self.ahead_slot.try_reserve_raw(index) {
            drop(installed);
            return BeginReturning::Wait(Arc::clone(self), WaitAhead::Idle);
        }
        let guard = ArcAheadGuard { host: Arc::clone(self), index };
        let (words, taken) = self.take_over(index, handle, prev_made);
        if words != [tag, i, generation] {
            // Written again meanwhile: looked at anew (the reservation goes
            // before the caller waits for it).
            return BeginReturning::Wait(Arc::clone(self), WaitAhead::Idle);
        }
        #[cfg(feature = "diagnostics")]
        {
            let buffer = self.buffers.lock().unwrap_or_else(|e| e.into_inner()).slots.contains(&index);
            let was = prev_made;
            let what = || match view_at(was as u32, (was >> 32) as u32) {
                _ if was == REMADE_AWAY => "a record that named another texture since".to_string(),
                Some(View::Shader(0, _)) | Some(View::Unordered(0, _, _)) => {
                    "a view of no resource (a null view of the title's)".to_string()
                }
                Some(View::Shader(r, _)) | Some(View::Unordered(r, _, _)) => {
                    format!("a view of an object, {}", crate::resource::shape(r as crate::object::This))
                }
                Some(View::Placed(_, resource, _)) => format!(
                    "a placed view: resource dimension {} {}x{} format {}",
                    resource[0], resource[4], resource[6], resource[8]
                ),
                Some(_) => "a view of another kind".to_string(),
                None => "a view that has ended".to_string(),
            };
            let showed = crate::slotfree::nulled(handle, buffer, what, || {
                let kept =
                    self.kept.get(index as usize).is_some_and(|k| k.lock().unwrap_or_else(|e| e.into_inner()).is_some());
                let from = match view_at(was as u32, (was >> 32) as u32) {
                    _ if was == REMADE_AWAY => "a record that named another texture since".to_string(),
                    Some(View::Placed(buffer, resource, desc)) => {
                        let at = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                        format!(
                            "a placed view (buffer {buffer}, resource dimension {}, view dimension {}) at {at:#x}, \
                             a mip handle {}",
                            resource[0],
                            desc[1],
                            crate::mips::is_handle(at)
                        )
                    }
                    Some(View::Shader(_, desc)) => {
                        format!("a view of an object, view dimension {:?}", desc.map(|d| d[1]))
                    }
                    Some(_) => "a view of another kind".to_string(),
                    None => "a view that has ended".to_string(),
                };
                format!(
                    "by Ahead (returning), made from {from}; a host resource kept {kept}; its null reason before {}",
                    self.null_why(index)
                )
            });
            let kept = self
                .kept
                .get(index as usize)
                .and_then(|k| k.lock().unwrap_or_else(|e| e.into_inner()).clone());
            if let (Some(showed), Some(texture)) = (showed, kept) {
                crate::host::let_go_at_null(&texture, index, handle, &showed, || {
                    use windows::core::Interface;
                    sibling_slots(self.kept.as_slice(), index, |kept| kept.as_raw() == texture.as_raw())
                });
            }
        }
        std::mem::forget(taken);
        drop(installed);
        BeginReturning::Clear(AheadClear { guard, handle, prev_made })
    }

    fn finish_clear_returning_ahead(&self, index: u32, handle: u64, prev_made: u64) {
        // No `SHADER_HEAPS` or `made_locks` lock is held across the D3D12 null
        // write, and `handle` is never dereferenced past Phase 1.
        #[cfg(test)]
        self.ahead_slot.fire_hook(index);
        if self.sampler {
            self.null_sampler(index);
        } else {
            null_view(self.cpu(index));
        }

        {
            let mut installed = self.made_locks[self.stripes.at(index)]
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            debug_assert!([prev_made, REMADE_AWAY].contains(&self.made[index as usize].load(Relaxed)));
            self.made[index as usize].store(0, Release);
            self.null_kind[index as usize].store(
                if self.sampler { NULL_KIND_OTHER } else { NULL_KIND_DEFAULT_SRV },
                std::sync::atomic::Ordering::Relaxed,
            );
            self.set_shift(index, 0);
            self.set_stride(index, 0);
            #[cfg(feature = "diagnostics")]
            self.set_null_why(index, 0);
            if !self.held_by_lists(index) {
                self.keep(index, None);
            }
            self.buffer_users.publish(&mut installed, index, None, None, None);
            self.note_buffer(index, None, By::Ahead, prev_made);
            crate::texevents::not_shown(handle);
        }
    }

    /// The view host slot `index` was made from, in a few words, with the
    /// title and host addresses of a buffer view (diagnostics). "null" for
    /// a slot never made or left null.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn describe_slot(&self, index: u32) -> Option<String> {
        if index >= self.count {
            return None;
        }
        let _stripe = self.lock_stripe(index);
        let key = self.made.get(index as usize)?.load(std::sync::atomic::Ordering::Relaxed);
        if key == 0 {
            return Some("null".into());
        }
        let view = view_at(key as u32, (key >> 32) as u32)?;
        let mut text: String = format!("{view:?}").chars().take(120).collect();
        if let Some((address, len)) = buffer_range(&view) {
            let host = crate::shadow::find(address, len.max(1)).map(|s| s.gpu(address));
            text.push_str(&format!(" title {address:#x}+{len:#x} host {host:#x?}"));
        }
        Some(text)
    }

    /// What a shader that picks title slot `index` of this view heap reads
    /// there, in a line (diagnostics, `XIAOHU_DUMP_DRAW_BYTES` `slot@`):
    /// whether the host slot is null (it holds no resource: a null view,
    /// which reads zeros), else the resource it views (dimension, size,
    /// levels, format); the view it was made from, and whether that is the
    /// one the title's slot (`handle`) holds now; why a placed texture view
    /// reads nothing; and for a texture of `crate::texevents` whether its
    /// first copy has drained. As now, on the
    /// thread that records the draw; slots that wait for a texture's host
    /// copy are made at submission (`crate::descriptor::make_waiting`).
    /// What [`HostHeap::describe_pick`] says of title slot `index`, as
    /// numbers to tell a change by (`crate::pickwatch`): the view the host
    /// slot was made from (0 none), the resource it holds (0 none), the
    /// view the title's slot (`handle`) holds now (0 none of ours), and its
    /// texture's state if the registry's (1 its first copy drained, 2 not,
    /// 3 no entry; 0 not the registry's). All 0 with 4 for a slot past the
    /// title's or a sampler heap.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn pick_key(&self, index: u32, handle: Option<u64>) -> (u64, usize, u64, u8) {
        let end = xiaohu_shader::emit::view_title_limit();
        if self.sampler || index >= self.count || (end != 0 && index >= end) {
            return (0, 0, 0, 4);
        }
        let made = {
            let _stripe = self.lock_stripe(index);
            self.made
                .get(index as usize)
                .map_or(0, |a| a.load(std::sync::atomic::Ordering::Relaxed))
        };
        let kept = self
            .kept
            .get(index as usize)
            .and_then(|k| k.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|r| windows::core::Interface::as_raw(r) as usize))
            .unwrap_or(0);
        let title = handle.filter(|&h| h != 0).map_or(0, |h| {
            let [tag, i, generation] = super::read_record::<3>(h);
            if tag == VIEW_TAG { u64::from(generation) << 32 | u64::from(i) } else { 0 }
        });
        let ready = match view_at(title as u32, (title >> 32) as u32).filter(crate::texevents::takes) {
            Some(view) => match crate::texevents::peek_ready(&view) {
                Some(true) => 1,
                Some(false) => 2,
                None => 3,
            },
            None => 0,
        };
        (made, kept, title, ready)
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn describe_pick(&self, index: u32, handle: Option<u64>) -> String {
        use std::fmt::Write as _;
        if self.sampler {
            return "a sampler heap".to_owned();
        }
        // A computed index is clamped to the end of the host's title slots
        // (`xiaohu_shader::emit::view_title_limit`), a null slot.
        let end = xiaohu_shader::emit::view_title_limit();
        if end != 0 && index >= end {
            return format!(
                "CLAMPED: past the host's title slots (they end at {end}; the title's heap has {}): the program reads \
                 the null slot, zeros",
                self.count
            );
        }
        if index >= self.count {
            return format!(
                "past the title's {} slots: one of the host's own (the null slot ends the title's)",
                self.count
            );
        }
        let made = {
            let _stripe = self.lock_stripe(index);
            self.made
                .get(index as usize)
                .map_or(0, |a| a.load(std::sync::atomic::Ordering::Relaxed))
        };
        let kept = self.kept.get(index as usize).and_then(|k| k.lock().unwrap_or_else(|e| e.into_inner()).clone());
        let mut text = String::new();
        match &kept {
            None => text.push_str("NULL (holds no resource: reads zeros)"),
            Some(resource) => {
                // SAFETY: a live resource the slot holds.
                let d = unsafe { resource.GetDesc() };
                let _ = write!(
                    text,
                    "holds {:?} {}x{}x{} levels {} format {}",
                    d.Dimension, d.Width, d.Height, d.DepthOrArraySize, d.MipLevels, d.Format.0
                );
            }
        }
        // The view in the title's slot now, and the one the host slot was
        // made from.
        let title = handle.filter(|&h| h != 0).map(|h| {
            let [tag, i, generation] = super::read_record::<3>(h);
            (tag == VIEW_TAG).then_some(u64::from(generation) << 32 | u64::from(i))
        });
        match made {
            0 => text.push_str("; made from nothing (never made, left null, or waiting)"),
            key => {
                let view = view_at(key as u32, (key >> 32) as u32);
                let words: String = view.map_or("a view gone since".to_owned(), |v| format!("{v:?}")).chars().take(200).collect();
                let _ = write!(text, "; made from {words}");
            }
        }
        match title {
            None => text.push_str("; no title slot"),
            Some(None) => text.push_str("; the title's slot holds no view of ours"),
            Some(Some(key)) if key == made => text.push_str("; the title's slot holds that view"),
            Some(Some(key)) => {
                let view = view_at(key as u32, (key >> 32) as u32);
                let words: String = view.map_or("a view gone since".to_owned(), |v| format!("{v:?}")).chars().take(200).collect();
                let _ = write!(text, "; the title's slot holds ANOTHER view: {words}");
            }
        }
        let why = self.null_why(index);
        if why == crate::nullviews::MISMATCH {
            let _ = write!(text, "; {}", crate::nullviews::name(why));
        } else if why != 0 {
            let _ = write!(text, "; reads nothing: {}", crate::nullviews::name(why));
        }
        // How far its texture is filled.
        let current = title.flatten().and_then(|key| view_at(key as u32, (key >> 32) as u32));
        if let Some(view) = current.as_ref().filter(|v| crate::texevents::takes(v)) {
            let _ = write!(
                text,
                "; registry texture: {}",
                match crate::texevents::peek_ready(view) {
                    Some(true) => "first copy drained",
                    Some(false) => "first copy NOT drained",
                    None => "NO entry of that description at its address",
                }
            );
        }
        text
    }
}

/// Logs `what` the first time it happens.
macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

/// [`once!`] at debug level: what is expected and harmless.
macro_rules! once_debug {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::debug!($($arg)*));
    }};
}

/// A view description from its words, with the format as the host has it.
pub(crate) fn srv_desc(words: &[u32; 10]) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    let mut words = *words;
    words[0] = crate::resource::pc_format(words[0]);
    // Promote single cubes to 1-cube arrays so all RDNA2 `dim = 3` image ops
    // lower uniformly as DXIL `TextureCubeArray`.
    if words[1] == D3D12_SRV_DIMENSION_TEXTURECUBE.0 as u32 {
        words[1] = D3D12_SRV_DIMENSION_TEXTURECUBEARRAY.0 as u32;
        words[8] = words[6];
        words[6] = 0;
        words[7] = 1;
    }
    // SAFETY: 40 bytes in the host's layout.
    unsafe {
        std::ptr::from_ref(&words)
            .cast::<D3D12_SHADER_RESOURCE_VIEW_DESC>()
            .read_unaligned()
    }
}

pub(crate) fn uav_desc(words: &[u32; 10]) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    let mut words = *words;
    words[0] = crate::resource::pc_format(words[0]);
    // SAFETY: 40 bytes in the host's layout.
    unsafe {
        std::ptr::from_ref(&words)
            .cast::<D3D12_UNORDERED_ACCESS_VIEW_DESC>()
            .read_unaligned()
    }
}

/// A buffer view of title memory at `address` on its host copy: the first
/// element moves by the copy's offset.
/// Bytes per element of a buffer view.
fn element_size(desc: &D3D12_SHADER_RESOURCE_VIEW_DESC) -> u64 {
    // SAFETY: a buffer view's union member.
    let buffer = unsafe { desc.Anonymous.Buffer };
    if buffer.StructureByteStride > 0 {
        u64::from(buffer.StructureByteStride)
    } else if buffer.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0 {
        4
    } else {
        crate::resource::element(desc.Format.0 as u32).map_or(0, |(bytes, _)| bytes)
    }
}

/// The title memory a buffer shader or unordered access view reads: its
/// address and length.
pub(crate) fn buffer_range(view: &View) -> Option<(u64, u64)> {
    let (base, words): (u64, &[u32; 10]) = match view {
        View::Shader(r, Some(desc)) => (
            crate::resource::buffer_bytes(*r as crate::object::This)?.0 as u64,
            desc,
        ),
        View::Placed(false, resource, desc) if resource[0] == 1 => (
            u64::from(desc[10]) | u64::from(desc[11]) << 32,
            desc[..10].try_into().ok()?,
        ),
        View::Unordered(r, _, Some(desc)) => {
            let base = crate::resource::buffer_bytes(*r as crate::object::This)?.0 as u64;
            return unordered_range(base, desc);
        }
        View::Placed(true, resource, desc) if resource[0] == 1 => {
            let base = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            return unordered_range(base, desc[..10].try_into().ok()?);
        }
        _ => return None,
    };
    let desc = srv_desc(words);
    let element = element_size(&desc);
    // SAFETY: a buffer view's union member.
    let buffer = unsafe { desc.Anonymous.Buffer };
    Some((
        base + buffer.FirstElement * element,
        u64::from(buffer.NumElements) * element,
    ))
}

/// The title memory the host slot of buffer view `view` is made on
/// (address, bytes): the whole buffer the view is of, which is what
/// [`make`] finds the host copy by. [`buffer_range`] is the part of it the
/// view reads.
fn buffer_extent_with_range(view: &View, known_range: Option<(u64, u64)>) -> Option<(u64, u64)> {
    match view {
        View::Shader(r, Some(_)) | View::Unordered(r, _, Some(_)) => {
            let (data, len) = crate::resource::buffer_bytes(*r as crate::object::This)?;
            Some((data as u64, len))
        }
        // The resource description's width, cut to the buffer it pads
        // (`crate::shadow::view_extent`).
        View::Placed(_, resource, desc) if resource[0] == 1 => {
            let base = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            let width = u64::from(resource[4]) | u64::from(resource[5]) << 32;
            if crate::perf_flags::desc_make_fast() && crate::heapfeed::holds(base, width) {
                return Some((base, width));
            }
            let read_end = known_range
                .or_else(|| buffer_range(view))
                .map_or(base.saturating_add(width), |(at, len)| at.saturating_add(len));
            Some((base, crate::shadow::view_extent(base, width, read_end)))
        }
        _ => None,
    }
}

/// The host copy buffer view `view` reads, and the title range (address,
/// bytes) it reads there; `None` for other views and empty ranges.
///
/// The copy is the one the view's slot shows: [`make`] finds it by the
/// whole buffer the view is of ([`buffer_extent`]). Looked up by the range
/// the view reads, as it was, the copy is another one wherever the two
/// lookups differ: for memory outside buffer objects, a view of a part of a
/// buffer that crosses a window line (the buffer's window is two cells, the
/// part's one), and for buffer objects, a part that also lies in a smaller
/// buffer object. The slot then showed a copy nothing brought up to date,
/// and what shaders wrote through it was looked for in the other copy.
pub(crate) fn buffer_copy(view: &View) -> Option<(crate::shadow::Found, u64, u64)> {
    buffer_copy_by(view).map(|(copy, _)| copy)
}

/// [`buffer_copy`], with the title range (address, bytes) the copy was
/// found by: the whole buffer, or the range the view reads.
pub(crate) fn buffer_copy_by(view: &View) -> Option<((crate::shadow::Found, u64, u64), (u64, u64))> {
    buffer_copy_watched(view)?.0
}

/// [`buffer_copy_by`] reusing a [`PrefoundBuffer`] already resolved during
/// [`make_with_buffer_for_stage`] (`XIAOHU_DESC_MAKE_FAST`), avoiding a second
/// `buffer_range` + `buffer_extent` + `shadow::found` lookup per staged view.
#[allow(clippy::type_complexity)]
pub(super) fn buffer_copy_by_with(
    view: &View,
    prefound: Option<PrefoundBuffer>,
) -> Option<((crate::shadow::Found, u64, u64), (u64, u64))> {
    buffer_copy_watched_with(view, prefound)?.0
}

/// The host copy as [`buffer_copy_by`] gives it, if the view's memory has
/// one, with the title memory `[start, end)` whose host copies decide the
/// answer: the range the view reads together with the whole buffer it is
/// of. While no change of the copies there is told
/// (`super::stage::changed`), the answer stands. `None` for other views and
/// empty ranges.
#[allow(clippy::type_complexity)]
pub(crate) fn buffer_copy_watched(
    view: &View,
) -> Option<(Option<((crate::shadow::Found, u64, u64), (u64, u64))>, (u64, u64))> {
    buffer_copy_watched_with(view, None)
}

#[allow(clippy::type_complexity)]
fn buffer_copy_watched_with(
    view: &View,
    prefound: Option<PrefoundBuffer>,
) -> Option<(Option<((crate::shadow::Found, u64, u64), (u64, u64))>, (u64, u64))> {
    let (address, len, extent, watch, pre_shadow) = match prefound {
        Some(p) => {
            let (address, len) = p.range.or_else(|| buffer_range(view))?;
            if len == 0 {
                return None;
            }
            let extent = Some(p.extent);
            let end = address.saturating_add(len);
            let watch = (p.extent.0.min(address), p.extent.0.saturating_add(p.extent.1.max(1)).max(end));
            (address, len, extent, watch, Some(p.found))
        }
        None => {
            let BufferWatch { read: (address, len), extent, watch } = buffer_watch(view)?;
            (address, len, extent, watch, None)
        }
    };
    if let Some((base, width)) = extent
        // (The console is lax: a view may begin past its buffer's end.)
        && address >= base
        && address - base < width.max(1)
    {
        let shadow = match pre_shadow {
            Some(found) => found,
            None => crate::shadow::found(base, width),
        };
        if let Some(shadow) = shadow {
            return Some((Some(((shadow, address, len), (base, width))), watch));
        }
    }
    let found = crate::shadow::found(address, len).map(|shadow| ((shadow, address, len), (address, len)));
    Some((found, watch))
}

/// The read, lookup extent and exact watch of a buffer view. Computing
/// these never looks up a second shadow after a descriptor was installed.
#[derive(Clone, Copy)]
pub(crate) struct BufferWatch {
    pub(crate) read: (u64, u64),
    extent: Option<(u64, u64)>,
    pub(crate) watch: (u64, u64),
}

impl BufferWatch {
    /// Descriptor validation uses the padded host allocation. Refreshes
    /// address the logical copy, which can end inside that allocation.
    pub(crate) fn checked_read(&self, offset_in: impl FnOnce(u64) -> Option<u64>) -> Option<(u64, u64)> {
        let (address, len) = self.read;
        offset_in(address)?;
        address.checked_add(len)?;
        Some((address, len))
    }
}

fn buffer_watch(view: &View) -> Option<BufferWatch> {
    let (address, len) = buffer_range(view)?;
    if len == 0 {
        return None;
    }
    let extent = buffer_extent_with_range(view, Some((address, len)));
    let end = address.saturating_add(len);
    let watch = extent.map_or((address, end), |(base, width)| {
        (base.min(address), base.saturating_add(width.max(1)).max(end))
    });
    Some(BufferWatch { read: (address, len), extent, watch })
}

/// [`buffer_range`] of an unordered access view of memory at `base`.
fn unordered_range(base: u64, words: &[u32; 10]) -> Option<(u64, u64)> {
    let desc = uav_desc(words);
    // SAFETY: a buffer view's union member.
    let buffer = unsafe { desc.Anonymous.Buffer };
    let element = if buffer.StructureByteStride > 0 {
        u64::from(buffer.StructureByteStride)
    } else if buffer.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0 {
        4
    } else {
        crate::resource::element(desc.Format.0 as u32)?.0
    };
    Some((
        base + buffer.FirstElement * element,
        u64::from(buffer.NumElements) * element,
    ))
}

/// The host resource a slot made by [`make`] views, if any.
pub(super) type Kept = Option<ID3D12Resource>;

/// An untyped buffer view (`first`, `count` elements of `element` bytes,
/// `offset` bytes into its host copy: a structured view and its stride, or
/// the title's raw view and 4) as a raw view: its first dword, its dwords,
/// and the bytes (0, 4, 8 or 12) by which it begins before the view's own.
/// Translated shaders read every untyped buffer through raw handles, at
/// `element * stride + offset` for a structured access (the stride from
/// the used-resource entry, or from the table by heap slot for a buffer
/// picked by index), and D3D12 leaves a raw read through a structured view
/// undefined. A raw view must begin on 16 bytes of its buffer
/// (`D3D12_RAW_UAV_SRV_BYTE_ALIGNMENT`); the console's untyped views begin
/// on any dword (the instance culling's index lists begin on 4). So the raw
/// view begins
/// on the 16 bytes at or below the view's start, with as many more dwords,
/// and the shader adds that shift to every byte offset through the slot and
/// takes it from the sizes it reports (`xiaohu_shader::emit::SLOT_SHIFTS`,
/// [`HostHeap::set_shift`]): it reads the view's own bytes, and the ones
/// before them are outside it. `None` where the bytes do not start on 4 or
/// are not whole dwords. A view of no elements has no dwords (and is
/// refused: left null, as the console's descriptor of no records reads
/// nothing).
fn raw_window(offset: u64, first: u64, count: u32, element: u32) -> Option<(u64, u32, u32)> {
    if element == 0 {
        return None;
    }
    let start = first.checked_mul(u64::from(element))?.checked_add(offset)?;
    let bytes = u64::from(count) * u64::from(element);
    if !start.is_multiple_of(4) || !bytes.is_multiple_of(4) {
        return None;
    }
    let shift = start % 16;
    let dwords = if bytes == 0 { 0 } else { u32::try_from((shift + bytes) / 4).ok()? };
    Some(((start - shift) / 4, dwords, shift as u32))
}

/// Whether the table of strides is kept for every slot a table's view can be in, not only
/// where a view is written into a title slot: the translator's typed atomics through
/// tables' views are on (`xiaohu_shader::emit::table_atomics`: an Intel card under Windows,
/// or as `XIAOHU_TABLE_ATOMICS` asks). Asked once, at the first view heap, which is made
/// after the host device. On every other host the table is written where and as it was.
fn table_atomics() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(xiaohu_shader::emit::table_atomics)
}

/// A view heap's table of element strides and typed integer view flags
/// (`xiaohu_shader::emit::SLOT_STRIDES`): the dwords shaders read, mapped, and (with
/// `XIAOHU_OPT_VIEW_MIRROR`, or with [`table_atomics`]) what each holds in memory of ours,
/// so that a store of the value a dword has skips the write-combined mapping.
pub(crate) struct Strides<B = ID3D12Resource> {
    /// Owns the mapped memory, including when `stage::REGION` holds
    /// the first heap's table after the title has released that heap.
    buffer: B,
    card: *mut u32,
    /// The copy: of the title's slots with `XIAOHU_OPT_VIEW_MIRROR` alone (as before the
    /// table was kept for other slots), of the whole table with [`table_atomics`], else
    /// empty (every store goes to the mapping).
    held: Box<[std::sync::atomic::AtomicU32]>,
    /// The table of both ([`Joined`]), which takes every stride given here.
    joined: Option<std::sync::Arc<Joined<B>>>,
}
// SAFETY: `buffer` owns the mapping for as long as `Strides` lives; a slot's
// dword is updated atomically in `held` and written volatile to the upload
// mapping ([`Strides::write`]).
unsafe impl Send for Strides<ID3D12Resource> {}
// SAFETY: as above.
unsafe impl Sync for Strides<ID3D12Resource> {}

impl<B> Strides<B> {
    /// Over the table mapped at `card` in `buffer`, of a heap with `count` title slots.
    fn new(buffer: B, card: *mut u32, count: u32) -> Self {
        let len = if table_atomics() {
            xiaohu_shader::emit::SLOT_STRIDES_COUNT as usize
        } else if crate::perf_flags::opt_view_mirror() {
            (count as usize).min(xiaohu_shader::emit::SLOT_STRIDES_COUNT as usize)
        } else {
            0
        };
        Self::with_held(buffer, card, len)
    }

    fn with_held(buffer: B, card: *mut u32, len: usize) -> Self {
        Self { buffer, card, held: (0..len).map(|_| std::sync::atomic::AtomicU32::new(0)).collect(), joined: None }
    }

    /// Slot `index`'s dword is `val`: stored unless the copy says it holds that.
    fn write(&self, index: u32, val: u32) {
        if index >= xiaohu_shader::emit::SLOT_STRIDES_COUNT {
            return;
        }
        if let Some(held) = self.held.get(index as usize)
            && held.swap(val, std::sync::atomic::Ordering::Relaxed) == val
        {
            return;
        }
        // SAFETY: inside the mapping; shaders read it while we write (a
        // dword, either value is one the slot had).
        unsafe { self.card.add(index as usize).write_volatile(val) };
        if let Some(joined) = &self.joined {
            joined.write(index, !xiaohu_shader::emit::JOINED_SHIFT, val);
        }
    }
}

/// With shift words, whether a view heap can be used with these of its tables made (the
/// joined one, the strides, the shifts). The joined table is written through the two
/// others: with any of the three missing it would say stride 0 or shift 0 of every view,
/// and the programs that read it would read other bytes. The heap is not made then, and
/// is asked for again.
fn joined_whole(made: [bool; 3]) -> bool {
    made == [true; 3]
}

/// With shift words (`xiaohu_shader::emit::shift_words_asked`): a view heap's table of
/// strides and its table of shifts in one, for the stages whose programs take a list
/// word's shift from the word (`xiaohu_shader::emit::JOINED_SHIFT`). It is bound in the
/// place of the table of shifts, and is written wherever either table is, so it says of
/// a slot what the two say, at the same time. The two stay as they are for the programs
/// that read them (replacements, the visibility programs).
pub(crate) struct Joined<B = ID3D12Resource> {
    /// Owns the mapped memory at `card`.
    buffer: B,
    card: *mut u32,
    /// What each dword holds; changed under its lock of `locks`.
    held: Box<[std::sync::atomic::AtomicU32]>,
    /// By slot: one store to a dword at a time, and gone out to the card before the
    /// next one of it (the unlock is a locked instruction, which empties the
    /// processor's write-combining buffer).
    locks: [Mutex<()>; 64],
}
// SAFETY: `buffer` owns the mapping for as long as `Joined` lives; a dword of it is
// written under its lock only ([`Joined::write`]).
unsafe impl Send for Joined<ID3D12Resource> {}
// SAFETY: as above.
unsafe impl Sync for Joined<ID3D12Resource> {}

impl<B> Joined<B> {
    /// Over the table mapped at `card` in `buffer`: `SLOT_STRIDES_COUNT` dwords of zero.
    fn new(buffer: B, card: *mut u32) -> Self {
        let held = (0..xiaohu_shader::emit::SLOT_STRIDES_COUNT).map(|_| std::sync::atomic::AtomicU32::new(0)).collect();
        Self { buffer, card, held, locks: std::array::from_fn(|_| Mutex::new(())) }
    }

    /// The bits `bits` of slot `index`'s dword are those of `val`. The stride and the
    /// shift of a slot may come from two threads; each kind has one writer of a slot at a
    /// time (as in the two tables), so a dword that has the bits already was stored with
    /// them by an earlier call of this writer.
    fn write(&self, index: u32, bits: u32, val: u32) {
        use std::sync::atomic::Ordering::Relaxed;
        let Some(held) = self.held.get(index as usize) else {
            return;
        };
        if held.load(Relaxed) & bits == val & bits {
            return;
        }
        let _one = self.locks[index as usize % self.locks.len()].lock().unwrap_or_else(|e| e.into_inner());
        let now = held.load(Relaxed) & !bits | val & bits;
        held.store(now, Relaxed);
        // SAFETY: inside the mapping, under the dword's lock; shaders read it while we
        // write, as the two tables' dwords.
        unsafe { self.card.add(index as usize).write_volatile(now) };
    }
}

/// The word of the table of strides for a slot written outside the title's view writes
/// (a staged view, a null, a raw view of ours): kept with [`table_atomics`] only, where
/// atomics through tables' views read it. Elsewhere nothing reads those dwords and they
/// stay as they were.
pub(super) fn write_stride(strides: Option<&Strides>, index: u32, val: u32) {
    if let Some(strides) = strides
        && table_atomics()
    {
        strides.write(index, val);
    }
}

/// A view heap's table of raw view shifts ([`HostHeap::set_shift`]): the
/// dwords shaders read, mapped, and what each of them holds, in memory of
/// ours.
///
/// The mapping is write-combined (the card's memory over the bus, or an
/// upload buffer). A store to it stays in the processor's write-combining
/// buffer, and the next locked instruction waits until that buffer has gone
/// out: the unlock of the lock its maker holds, at every view made. So a
/// dword is stored only when its slot's shift changes, and the table is
/// never read back.
pub(crate) struct Shifts<B = ID3D12Resource> {
    /// Backing resource owning the mapped memory at `card`, kept alive for as
    /// long as any `Arc<Shifts>` (including `stage::REGION`) exists.
    buffer: B,
    card: *mut u32,
    /// The shift each dword holds (0, 4, 8 or 12: `raw_window`).
    held: Box<[std::sync::atomic::AtomicU8]>,
    /// Bumped whenever any slot's shift value changes in place (`write_shift`).
    epoch: std::sync::atomic::AtomicU64,
    /// The table of both ([`Joined`]), which takes every shift given here.
    joined: Option<std::sync::Arc<Joined<B>>>,
}
// SAFETY: `buffer` owns the mapping for as long as `Shifts` lives; a slot's
// dword has one writer at a time ([`write_shift`]).
unsafe impl Send for Shifts<ID3D12Resource> {}
// SAFETY: as above.
unsafe impl Sync for Shifts<ID3D12Resource> {}

/// Shifts stored to a table, and those its slot held already (diagnostics
/// builds).
#[cfg(feature = "diagnostics")]
static SHIFTS_SET: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

impl<B> Shifts<B> {
    /// Over the table mapped at `card`, kept alive by `buffer`:
    /// `SLOT_STRIDES_COUNT` dwords of zero.
    fn new(buffer: B, card: *mut u32) -> Self {
        let held = (0..xiaohu_shader::emit::SLOT_STRIDES_COUNT).map(|_| std::sync::atomic::AtomicU8::new(0)).collect();
        Self { buffer, card, held, epoch: std::sync::atomic::AtomicU64::new(0), joined: None }
    }
}

/// Host slot `index` of the heap whose table is `shifts` (none: no table)
/// holds a view that begins `shift` bytes early ([`HostHeap::set_shift`]).
/// By the slot's one maker at a time: the thread a staging slot is with, a
/// list's own slot, the title's writer of a slot of its heap.
pub(super) fn write_shift<B>(shifts: Option<&Shifts<B>>, index: u32, shift: u32) {
    use std::sync::atomic::Ordering::Relaxed;
    let Some((shifts, held)) = shifts.and_then(|s| Some((s, s.held.get(index as usize)?))) else {
        return;
    };
    // (A shift past a byte never equals what is held, and is stored.)
    let same = u32::from(held.load(Relaxed)) == shift;
    #[cfg(feature = "diagnostics")]
    SHIFTS_SET[usize::from(same)].fetch_add(1, Relaxed);
    if same {
        return;
    }
    held.store(shift as u8, Relaxed);
    // SAFETY: inside the mapping; shaders read it while we write (a
    // dword, written with the slot's descriptor, which they read at the
    // same time likewise).
    unsafe { shifts.card.add(index as usize).write_volatile(shift) };
    if let Some(joined) = &shifts.joined {
        joined.write(index, xiaohu_shader::emit::JOINED_SHIFT, xiaohu_shader::emit::joined_shift(shift));
    }
    shifts.epoch.fetch_add(1, std::sync::atomic::Ordering::Release);
}

/// The report's line (diagnostics builds).
#[cfg(feature = "diagnostics")]
pub(super) fn shifts_line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    let [stored, same] = [0, 1].map(|i| SHIFTS_SET[i].swap(0, Relaxed) as f64 / frames);
    tracing::debug!(
        "  raw view shifts per frame: {stored:.0} stored to the heap's table, {same:.0} left as the slot's shift was already"
    );
}

/// Whether the host accepts a buffer view with these fields of a buffer of
/// `width` bytes. It removes the device for one it does not (view creation
/// returns nothing), and the console is laxer: the title's heap holds
/// views past their memory's end, of no elements, of typeless formats
/// without the raw flag, with strides the host has no structured buffers
/// for. Since every buffer view of the heap is made for shaders that pick
/// them by index, one such view ended the run.
fn buffer_view_ok(
    format: DXGI_FORMAT,
    first: u64,
    count: u32,
    stride: u32,
    raw: bool,
    width: u64,
    uav: bool,
) -> bool {
    use crate::resource::family;
    let f = format.0 as u32;
    let element = if raw {
        // raw: R32 typeless, counted in dwords, starting on 16 bytes
        if format != DXGI_FORMAT_R32_TYPELESS || stride != 0 || !first.is_multiple_of(4) {
            return false;
        }
        4
    } else if stride > 0 {
        // structured: no format, a stride the host takes
        if format != DXGI_FORMAT_UNKNOWN || stride > 2048 || !stride.is_multiple_of(4) {
            return false;
        }
        u64::from(stride)
    } else {
        // typed: a format with a size that is not typeless
        let typeless = family(f) == f && family(f + 1) == f;
        match crate::resource::element(f) {
            Some((bytes, 1)) if f != 0 && !typeless && bytes > 0 => bytes,
            _ => return false,
        }
    };
    count > 0
        && first
            .checked_add(u64::from(count))
            .and_then(|end| end.checked_mul(element))
            .is_some_and(|end| end <= width)
        && (raw || stride > 0 || {
            // VKD3D-Proton derives the typed UAV bit from storage images.
            // Buffer UAVs use storage texel buffers, e.g. R32G32B32_FLOAT on RADV.
            let required = if uav && !crate::host::on_wine() {
                D3D12_FORMAT_SUPPORT1_BUFFER | D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW
            } else {
                D3D12_FORMAT_SUPPORT1_BUFFER
            };
            buffer_format_support(format).0 & required.0 == required.0
        })
}

fn buffer_srv_view_ok(format: DXGI_FORMAT, buffer: &D3D12_BUFFER_SRV, width: u64) -> bool {
    buffer_view_ok(
        format,
        buffer.FirstElement,
        buffer.NumElements,
        buffer.StructureByteStride,
        buffer.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0,
        width,
        false,
    )
}

fn buffer_uav_view_ok(format: DXGI_FORMAT, buffer: &D3D12_BUFFER_UAV, width: u64) -> bool {
    buffer_view_ok(
        format,
        buffer.FirstElement,
        buffer.NumElements,
        buffer.StructureByteStride,
        buffer.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0,
        width,
        true,
    )
}

/// Typed buffer views need the device's format support as well as a legal
/// byte range. An element size alone does not imply buffer support.
fn buffer_format_support(format: DXGI_FORMAT) -> D3D12_FORMAT_SUPPORT1 {
    if !(0..256).contains(&format.0) {
        return D3D12_FORMAT_SUPPORT1_NONE;
    }
    host()
        .and_then(|host| host.format_support(format.0 as u32))
        .unwrap_or(D3D12_FORMAT_SUPPORT1_NONE)
}

/// Whether the `failures`-th dynamic-slot refusal is worth a warning line:
/// the first, and every 1024th after — exhaustion that persists stays
/// visible in the log without a line per refused take.
fn dynamic_refusal_due(failures: u64) -> bool {
    failures == 1 || failures % 1024 == 0
}

/// How many of `count` elements of `element` bytes from `first` on lie in
/// `width` bytes: the console lets a view reach past its buffer's end, the
/// host refuses one (and the slot was left null: every read of it zero). A
/// view with no element inside keeps its count (and is refused).
/// Bytes a typed buffer view reaches past the last element the title gave
/// it, within its host copy ([`elements_inside`] still bounds it there; owned
/// copies are whole 64 KiB). The console does not stop a typed access at the
/// view's last element: `CS_GenerateRayCoords` (022eb4531da1421b) appends
/// 80 x 46 ray-tile blocks to a two-class list of 80 x 45 entries a class, and
/// the classified reconstructions (d9978c76c746d809, 982f3cccd5c04294) read
/// them back by group. When every block is one class (open sky), 80 entries
/// land past the view. Dropped on the host (and read back as zeros), their
/// blocks were never rebuilt and kept the fog and clouds of two frames before:
/// squares in the sky while the camera turns.
const VIEW_SLACK: u64 = 4096;

/// `count` elements of `element` bytes, and [`VIEW_SLACK`] bytes more.
fn with_slack(count: u32, element: u64) -> u32 {
    if element == 0 || count == 0 {
        return count;
    }
    count.saturating_add(u32::try_from(VIEW_SLACK / element).unwrap_or(0))
}

/// Advances a buffer view by a byte offset without allowing its element index to wrap.
fn first_after_offset(first: u64, offset: u64, element: u64) -> Option<u64> {
    if element == 0 || !offset.is_multiple_of(element) {
        return None;
    }
    first.checked_add(offset / element)
}

#[cfg(test)]
mod first_after_offset_tests {
    use super::{DXGI_FORMAT_R32_TYPELESS, buffer_view_ok, first_after_offset};

    #[test]
    fn an_offset_cannot_wrap_a_buffer_view_into_a_valid_range() {
        let first = u64::MAX - 1;
        let offset = 8;
        let element = 4;
        let wrapped = first.wrapping_add(offset / element);

        assert_eq!(wrapped, 0);
        assert!(buffer_view_ok(
            DXGI_FORMAT_R32_TYPELESS,
            wrapped,
            1,
            0,
            true,
            4096,
            false,
        ));
        assert_eq!(first_after_offset(first, offset, element), None);
        assert_eq!(first_after_offset(u64::MAX - 1, 2, 1), None);
    }

    #[test]
    fn an_offset_advances_only_by_aligned_elements() {
        assert_eq!(first_after_offset(3, 16, 4), Some(7));
        assert_eq!(first_after_offset(3, 3, 4), None);
        assert_eq!(first_after_offset(3, 0, 0), None);
    }
}

fn elements_inside(first: u64, count: u32, element: u64, width: u64) -> u32 {
    let room = (width / element.max(1)).saturating_sub(first);
    match u32::try_from(room) {
        Ok(0) | Err(_) => count,
        Ok(room) => count.min(room),
    }
}

/// Diagnostics: a buffer view left null, and why (one of [`buffer_null`],
/// named as `crate::nullviews` names it). Told at each doubling of the
/// distinct views of a kind.
fn left_null(_why: u8, _unordered: bool, _address: u64, _len: u64, _element: u64, _first: u64) {
    #[cfg(feature = "diagnostics")]
    {
        type Seen = std::collections::BTreeMap<(u8, bool, u64), std::collections::HashSet<(u64, u64)>>;
        static SEEN: Mutex<Seen> = Mutex::new(Seen::new());
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        let views = seen.entry((_why, _unordered, _element)).or_default();
        if views.insert((_address, _len)) && views.len().is_power_of_two() {
            if _why == buffer_null::NO_ELEMENTS {
                tracing::info!(
                    views = views.len(),
                    unordered = _unordered,
                    element = _element,
                    first = _first,
                    len = _len,
                    address = format_args!("{_address:#x}"),
                    "buffer views left null: {}",
                    crate::nullviews::name(_why)
                );
            } else {
                tracing::warn!(
                    views = views.len(),
                    unordered = _unordered,
                    element = _element,
                    first = _first,
                    len = _len,
                    address = format_args!("{_address:#x}"),
                    "buffer views left null: {}",
                    crate::nullviews::name(_why)
                );
            }
        }
    }
}

/// Why a buffer view's host slot reads nothing, as `crate::nullviews`
/// counts it (its names there): no host copy of its memory; a typed view
/// not on an element of its copy, the copy a buffer of its own; the same
/// in the fed heap, with no buffer of those bytes on the
/// element's grid (`crate::shadow::Shadow::on_element`); a typeless typed view of channels under
/// 32 bits; no element; no element inside the copy; a raw view the host
/// refuses; another view the host refuses (format, stride); unordered
/// access to a copy shaders cannot write. Then two that are not made by
/// [`make`]: a structured view made structured as its bytes do not start
/// on 16 of its copy, which is not null but read through raw handles
/// (`crate::nullviews::MISMATCH`); a root view not on 16 bytes whose
/// program adds no bias to its offsets (`crate::draw`, root SRVs).
pub(crate) mod buffer_null {
    pub(crate) const NO_COPY: u8 = 10;
    pub(crate) const OFF_ELEMENT: u8 = 11;
    pub(crate) const OFF_ELEMENT_NO_ALIAS: u8 = 12;
    pub(crate) const TYPELESS: u8 = 13;
    pub(crate) const NO_ELEMENTS: u8 = 14;
    pub(crate) const PAST_END: u8 = 15;
    pub(crate) const RAW_REFUSED: u8 = 16;
    pub(crate) const REFUSED: u8 = 17;
    pub(crate) const NOT_WRITABLE: u8 = 18;
    #[cfg(feature = "diagnostics")]
    pub(crate) const STRUCTURED_OFF_16: u8 = 19;
    #[cfg(feature = "diagnostics")]
    pub(crate) const ROOT_OFF_16: u8 = 20;
}

/// Diagnostics: why the buffer view being made reads nothing
/// (`crate::nullviews`, one of [`buffer_null`]), counted for the path
/// making it.
fn null_buffer(_why: u8) {
    #[cfg(feature = "diagnostics")]
    crate::nullviews::made_null(_why);
}

/// Whether a structured view (`first`, `count` elements of `stride` bytes,
/// `offset` bytes into its host copy) is left structured by
/// [`raw_window`] for its start alone: whole dwords, but not starting on
/// 16 bytes.
#[cfg(feature = "diagnostics")]
fn structured_off_16(offset: u64, first: u64, count: u32, stride: u32) -> bool {
    let bytes = u64::from(count) * u64::from(stride);
    stride != 0
        && bytes.is_multiple_of(4)
        && u32::try_from(bytes / 4).is_ok()
        && first
            .checked_mul(u64::from(stride))
            .and_then(|b| b.checked_add(offset))
            .is_some_and(|start| !start.is_multiple_of(16))
}

/// Diagnostics: a buffer view made (`crate::nullviews::BUFFER_HOW`), from
/// the title's description `title` with `format`: as a raw view from the
/// 16 bytes at or below an untyped view's bytes, by the bytes it begins
/// early (`shift`, see `raw_window`), a structured view's and the title's
/// raw view's apart; else by the description. A structured view left
/// structured for its start alone (none is: `raw_window` takes any start on
/// 4) is noted as read through raw handles (`crate::nullviews::MISMATCH`)
/// for the stage that reads it.
#[cfg(feature = "diagnostics")]
fn made_how(unordered: bool, format: DXGI_FORMAT, title: (u64, u32, u32, bool), shift: Option<u32>, offset: u64) {
    use crate::nullviews as n;
    let (first, count, stride, title_raw) = title;
    let how = if let Some(shift) = shift {
        let by = (shift / 4) as usize;
        if title_raw { n::HOW_RAW + by } else { n::HOW_STRUCTURED_RAW + by }
    } else if format == DXGI_FORMAT_UNKNOWN && stride > 0 {
        if structured_off_16(offset, first, count, stride) {
            n::made(n::MISMATCH);
            n::HOW_STRUCTURED_OFF_16
        } else {
            n::HOW_STRUCTURED_OTHER
        }
    } else {
        n::HOW_TYPED
    };
    n::BUFFER_HOW[usize::from(unordered)][how].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Diagnostics: which refusal of [`buffer_view_ok`] a view met.
fn refusal(format: DXGI_FORMAT, first: u64, count: u32, raw: bool, unit: u64, width: u64) -> u8 {
    use buffer_null as w;
    let f = format.0 as u32;
    if count == 0 {
        w::NO_ELEMENTS
    } else if first.saturating_mul(unit.max(1)) >= width {
        w::PAST_END
    } else if raw {
        w::RAW_REFUSED
    } else if f != 0 && crate::resource::family(f) == f && crate::resource::family(f + 1) == f {
        w::TYPELESS
    } else {
        w::REFUSED
    }
}

/// The typed format a typed shader view of a typeless format is made in,
/// for the typeless formats of 32-bit channels (R32G32B32A32, R32G32B32,
/// R32G32, R32): its float one. The host takes no typeless typed view;
/// translated shaders declare every typed buffer they read with float
/// channels (`xiaohu-shader` `emit/lower.rs`, `buffer_load_format_*`),
/// and a load of 32-bit channels converts nothing whatever the number
/// format, so the float format gives the shader the title's bits as any
/// of the family would. Narrower typeless formats (whose number format
/// changes the values) are left refused.
fn typeless_as_float(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    Some(match format {
        DXGI_FORMAT_R32G32B32A32_TYPELESS => DXGI_FORMAT_R32G32B32A32_FLOAT,
        DXGI_FORMAT_R32G32B32_TYPELESS => DXGI_FORMAT_R32G32B32_FLOAT,
        DXGI_FORMAT_R32G32_TYPELESS => DXGI_FORMAT_R32G32_FLOAT,
        DXGI_FORMAT_R32_TYPELESS => DXGI_FORMAT_R32_FLOAT,
        _ => return None,
    })
}

fn parse_copy_memo(raw: Option<&str>) -> bool {
    raw.map(str::trim).is_some_and(|v| {
        v.eq_ignore_ascii_case("1")
            || v.eq_ignore_ascii_case("on")
            || v.eq_ignore_ascii_case("true")
            || v.eq_ignore_ascii_case("yes")
    })
}

/// Whether opt-in per-list thread-local buffer copy memoization (`find_in_list`)
/// is enabled (`XIAOHU_COPY_MEMO` / `VICTORY_COPY_MEMO`, default off / `0`;
/// `1`/`on`/`true`/`yes` enables).
pub(crate) fn copy_memo() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("XIAOHU_COPY_MEMO")
            .or_else(|_| std::env::var("VICTORY_COPY_MEMO"))
            .ok();
        let on = parse_copy_memo(raw.as_deref());
        if on {
            tracing::info!("descriptor: XIAOHU_COPY_MEMO=1, per-list weak shadow copy memo enabled");
        }
        on
    })
}

/// Slots in a thread's per-list shadow lookup memo ([`CopyMemo`]).
const LIST_MEMO_SLOTS: usize = 64;

/// Direct-mapped per-list shadow lookup cache invalidated whenever the active
/// list, shadow stage sequence (`crate::descriptor::stage::seq`), or frame
/// counter (`crate::frame::current`) advances.
///
/// Stores `Weak<T>` rather than `Arc<T>` so thread-local slots never elevate
/// `Arc::strong_count` above 1 or pin idle streaming windows across threads
/// when a command list is closed or reset on another thread.
struct CopyMemo<T> {
    list: usize,
    seq: u64,
    frame: u64,
    slots: Vec<Option<(u64, u64, std::sync::Weak<T>)>>,
    filled: usize,
}

impl<T> Default for CopyMemo<T> {
    fn default() -> Self {
        Self { list: 0, seq: 0, frame: 0, slots: Vec::new(), filled: 0 }
    }
}

impl<T> CopyMemo<T> {
    fn clear(&mut self) {
        if self.filled > 0 {
            self.slots.iter_mut().for_each(|s| *s = None);
            self.filled = 0;
        }
        self.list = 0;
    }

    fn clear_for(&mut self, list: usize) {
        if list == 0 || self.list == list {
            self.clear();
        }
    }

    fn slot_index(address: u64, len: u64) -> usize {
        let h = (address ^ (address >> 17) ^ len.rotate_left(29)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        ((h >> 58) as usize) % LIST_MEMO_SLOTS
    }

    fn get_or_insert_with(
        &mut self,
        list: usize,
        seq_before: u64,
        frame_before: u64,
        address: u64,
        len: u64,
        mut read_seq: impl FnMut() -> u64,
        mut read_frame: impl FnMut() -> u64,
        on_hit: impl FnOnce(&T),
        lookup: impl FnOnce(u64, u64) -> Option<std::sync::Arc<T>>,
    ) -> Option<std::sync::Arc<T>> {
        if self.list != list || self.seq != seq_before || self.frame != frame_before {
            self.clear();
            self.list = list;
            self.seq = seq_before;
            self.frame = frame_before;
        }
        if self.slots.is_empty() {
            self.slots.resize_with(LIST_MEMO_SLOTS, || None);
        }
        let i = Self::slot_index(address, len);
        if let Some((a, l, weak)) = &self.slots[i]
            && *a == address
            && *l == len
        {
            if let Some(arc) = weak.upgrade() {
                // Re-validate stage sequence and frame after upgrading the weak
                // handle: a concurrent stage::changed() between the initial
                // sequence read and the hit can leave the old Arc alive via
                // another list, so Weak::upgrade() alone cannot prove freshness.
                if read_seq() == seq_before && read_frame() == frame_before {
                    on_hit(&arc);
                    return Some(arc);
                }
                self.clear_for(list);
                drop(arc);
                return lookup(address, len);
            }
            // The cached target was evicted: clear the dead weak entry and fall
            // through to a fresh lookup.
            self.slots[i] = None;
            self.filled -= 1;
        }
        let found = lookup(address, len)?;
        // Only populate the cache if neither the stage sequence nor the frame
        // advanced while `lookup` ran; otherwise discard stale entries for this
        // list without caching a potentially superseded mapping.
        if read_seq() == seq_before && read_frame() == frame_before {
            if self.slots[i].is_none() {
                self.filled += 1;
            }
            self.slots[i] = Some((address, len, std::sync::Arc::downgrade(&found)));
        } else {
            self.clear_for(list);
        }
        Some(found)
    }
}

thread_local! {
    /// Address of the `HostList` whose draw/dispatch this thread is binding
    /// (`draw::State::bind`), or 0 outside a bind scope.
    static MEMO_LIST: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Per-thread weak memo of `crate::shadow::find` lookups scoped to a single
    /// list, stage sequence, and frame.
    static COPY_MEMO: std::cell::RefCell<CopyMemo<crate::shadow::Shadow>> =
        std::cell::RefCell::new(CopyMemo::default());
}

/// RAII guard restoring [`MEMO_LIST`] when a bind scope exits.
/// Holds `None` when `XIAOHU_COPY_MEMO` is disabled so neither entry nor drop
/// touches `MEMO_LIST` TLS.
pub(crate) struct MemoScope(Option<usize>);

impl Drop for MemoScope {
    fn drop(&mut self) {
        if let Some(prev) = self.0 {
            MEMO_LIST.set(prev);
        }
    }
}

#[inline]
fn memo_scope_with(list: usize, enabled: bool) -> MemoScope {
    if !enabled {
        return MemoScope(None);
    }
    let prev = MEMO_LIST.get();
    MEMO_LIST.set(list);
    MemoScope(Some(prev))
}

/// Scopes [`find_in_list`] lookups on this thread to `list` until dropped.
/// Returns a no-op guard without touching TLS when `XIAOHU_COPY_MEMO` is off.
#[inline]
pub(crate) fn memo_scope(list: usize) -> MemoScope {
    memo_scope_with(list, copy_memo())
}

/// Clears this thread's [`CopyMemo`] if it currently holds entries for `list`
/// (or unconditionally when `list == 0`).
#[inline]
pub(crate) fn clear_list_memo(list: usize) {
    if !copy_memo() {
        return;
    }
    COPY_MEMO.with(|m| m.borrow_mut().clear_for(list));
}

/// Looks up a title-memory shadow copy via the fed-heap fast path and this
/// thread's per-list weak [`CopyMemo`] while inside [`memo_scope`] and
/// `XIAOHU_COPY_MEMO=1`; falls back directly to [`crate::shadow::find`] without
/// touching TLS when `XIAOHU_COPY_MEMO` is off (default) or outside a bind scope.
#[track_caller]
pub(crate) fn find_in_list(address: u64, len: u64) -> Option<std::sync::Arc<crate::shadow::Shadow>> {
    if !copy_memo() {
        return crate::shadow::find(address, len);
    }
    let list = MEMO_LIST.get();
    if list == 0 {
        return crate::shadow::find(address, len);
    }
    if let Some(fed) = crate::heapfeed::copy_holding(address, len) {
        return Some(fed.clone());
    }
    let seq_before = crate::descriptor::stage::buffer_seq();
    let frame_before = crate::frame::current();
    COPY_MEMO.with(|m| {
        m.borrow_mut().get_or_insert_with(
            list,
            seq_before,
            frame_before,
            address,
            len,
            crate::descriptor::stage::buffer_seq,
            crate::frame::current,
            |shadow| shadow.used_again(),
            crate::shadow::find,
        )
    })
}

fn find_buffer(address: u64, len: u64) -> Option<crate::shadow::Found> {
    if copy_memo() {
        find_in_list(address, len).map(crate::shadow::Found::Shared)
    } else {
        crate::shadow::found(address, len)
    }
}

fn buffer_srv(
    shadow: &Shadow,
    address: u64,
    len: u64,
    desc: D3D12_SHADER_RESOURCE_VIEW_DESC,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) -> Result<(Kept, u32), BufferFailure> {
    let (on_grid, shift) = buffer_srv_on(shadow, address, len, desc, at)?;
    Ok((Some(on_grid.unwrap_or_else(|| shadow.buffer.clone())), shift))
}

/// Why a placed shader view of a buffer has no [`fed_bytes`].
pub(super) enum NotFed {
    /// Typed: the title gave it a format.
    Typed,
    /// The buffer it is of, or the bytes it reads, not wholly in the fed
    /// heap (or no heap fed, or before its card buffer is made);
    /// or it reads no bytes.
    Outside,
}

/// The bytes the view `resource`, `desc` reads (a placed shader view of a
/// buffer), their address and length, if the title describes it as raw or
/// structured and its buffer and they lie in the graphics heap fed in the
/// card's memory (`crate::heapfeed`).
///
/// Every title buffer that lies in the fed heap answers with the fed heap's
/// one copy (`crate::shadow`'s lookup: a buffer of the heap shares it,
/// `crate::heapfeed::holding`), made once and kept for the run. The other
/// classes a lookup answers first lie in other reservations of the title's
/// (buffer objects and taken buffers in the write-combined and coherent
/// heaps, the alias pool, the pager's window), and the heap's own title
/// buffer, registered over all of it, holds the view's buffer. So the bytes
/// such a view reads are that copy's, at their place in it, whatever the
/// title registers or releases meanwhile: a list names them by their place
/// in the heap view (`xiaohu_shader::emit::BYTES_IN_HEAP`, `crate::draw`)
/// with no view made and no lookup, and no change can meet them.
///
/// Typed views are left to [`make`]: a shader reads them through a typed
/// handle. The views the title makes at every draw are the raw ones of a
/// table's fill; its
/// address binders' are raw, structured or typed as their caller says.
pub(super) fn fed_bytes(resource: &[u32; 14], desc: &[u32; 16]) -> Result<(u64, u32), NotFed> {
    let words: &[u32; 10] = desc[..10].try_into().unwrap_or(&[0; 10]);
    let desc_host = srv_desc(words);
    // SAFETY: a buffer view's union member.
    let b = unsafe { desc_host.Anonymous.Buffer };
    // As `buffer_srv_on` tells the untyped views it makes raw (`raw_window`).
    let raw = desc_host.Format == DXGI_FORMAT_R32_TYPELESS && b.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0;
    let structured = desc_host.Format == DXGI_FORMAT_UNKNOWN && b.StructureByteStride > 0;
    if !raw && !structured {
        return Err(NotFed::Typed);
    }
    let base = u64::from(desc[10]) | u64::from(desc[11]) << 32;
    let width = u64::from(resource[4]) | u64::from(resource[5]) << 32;
    let element = element_size(&desc_host);
    let read = base.checked_add(b.FirstElement.saturating_mul(element)).unwrap_or(u64::MAX);
    let bytes = u64::from(b.NumElements) * element;
    match u32::try_from(bytes) {
        Ok(len)
            if len > 0
                && crate::heapfeed::copy_holding(base, width.max(1)).is_some()
                && crate::heapfeed::holds(read, bytes) =>
        {
            Ok((read, len))
        }
        _ => Err(NotFed::Outside),
    }
}

/// Pure shape-only decode for `XIAOHU_FAST_PLACED_VIEW` L1 cache:
/// returns `Some((byte_offset, byte_len, width_clamped))` for raw/structured
/// buffer views whose byte length fits in `u32` and is non-zero, independent of
/// `base` address so it can be cached per `Shape`.
#[inline]
pub(super) fn fed_buffer_layout(resource: &[u32; 14], words: &[u32; 10]) -> Option<(u64, u32, u64)> {
    let raw_fmt = words[0];
    let fmt = if raw_fmt == 0 || raw_fmt == DXGI_FORMAT_R32_TYPELESS.0 as u32 {
        raw_fmt
    } else {
        crate::resource::pc_format(raw_fmt)
    };
    let (num_elements, stride, flags) = if words[1] == D3D12_SRV_DIMENSION_TEXTURECUBE.0 as u32 {
        (0u32, 1u32, words[6])
    } else {
        (words[6], words[7], words[8])
    };
    let raw = fmt == DXGI_FORMAT_R32_TYPELESS.0 as u32 && (flags & D3D12_BUFFER_SRV_FLAG_RAW.0 as u32) != 0;
    let structured = fmt == DXGI_FORMAT_UNKNOWN.0 as u32 && stride > 0;
    if !raw && !structured {
        return None;
    }
    let first_element = u64::from(words[4]) | u64::from(words[5]) << 32;
    let element = if stride > 0 { u64::from(stride) } else { 4u64 };
    let byte_offset = first_element.saturating_mul(element);
    let bytes = u64::from(num_elements) * element;
    let len = u32::try_from(bytes).ok()?;
    if len == 0 {
        return None;
    }
    let width = (u64::from(resource[4]) | u64::from(resource[5]) << 32).max(1);
    Some((byte_offset, len, width))
}

#[cfg(test)]
#[inline]
fn fed_bytes_decode(resource: &[u32; 14], words: &[u32; 10], base: u64) -> Result<(u64, u64, u64), NotFed> {
    let raw_fmt = words[0];
    let fmt = if raw_fmt == 0 || raw_fmt == DXGI_FORMAT_R32_TYPELESS.0 as u32 {
        raw_fmt
    } else {
        crate::resource::pc_format(raw_fmt)
    };
    let (num_elements, stride, flags) = if words[1] == D3D12_SRV_DIMENSION_TEXTURECUBE.0 as u32 {
        (0u32, 1u32, words[6])
    } else {
        (words[6], words[7], words[8])
    };
    let raw = fmt == DXGI_FORMAT_R32_TYPELESS.0 as u32 && (flags & D3D12_BUFFER_SRV_FLAG_RAW.0 as u32) != 0;
    let structured = fmt == DXGI_FORMAT_UNKNOWN.0 as u32 && stride > 0;
    if !raw && !structured {
        return Err(NotFed::Typed);
    }
    let first_element = u64::from(words[4]) | u64::from(words[5]) << 32;
    let element = if stride > 0 { u64::from(stride) } else { 4u64 };
    let width = u64::from(resource[4]) | u64::from(resource[5]) << 32;
    let read = base.checked_add(first_element.saturating_mul(element)).unwrap_or(u64::MAX);
    let bytes = u64::from(num_elements) * element;
    Ok((read, bytes, width))
}

/// [`buffer_srv`] on `shadow`, the copy of the title buffer `[address,
/// address + len)`: the buffer of the host's on the element grid it was
/// made on instead of the copy's own (a typed view off the copy's elements,
/// `crate::shadow::Shadow::on_element`), and the bytes its raw view begins
/// early by.
fn buffer_srv_on(
    shadow: &crate::shadow::Shadow,
    address: u64,
    len: u64,
    mut desc: D3D12_SHADER_RESOURCE_VIEW_DESC,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) -> Result<(Option<ID3D12Resource>, u32), BufferFailure> {
    use buffer_null as w;
    let offset = shadow.offset(address);
    #[cfg(feature = "diagnostics")]
    let title_format = desc.Format;
    // A structured view, or the title's raw view, as a raw view from the
    // 16 bytes at or below its bytes (see `raw_window`).
    // SAFETY: a buffer view's union member.
    let structured = unsafe { desc.Anonymous.Buffer };
    let title_raw = desc.Format == DXGI_FORMAT_R32_TYPELESS && structured.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0;
    let element = match () {
        () if title_raw => 4,
        () if desc.Format == DXGI_FORMAT_UNKNOWN => structured.StructureByteStride,
        () => 0,
    };
    let window = raw_window(offset, structured.FirstElement, structured.NumElements, element);
    if let Some((first, count, _)) = window {
        desc.Format = DXGI_FORMAT_R32_TYPELESS;
        desc.Anonymous.Buffer = D3D12_BUFFER_SRV {
            FirstElement: first,
            NumElements: count,
            StructureByteStride: 0,
            Flags: D3D12_BUFFER_SRV_FLAG_RAW,
        };
    }
    let shift = window.map_or(0, |w| w.2);
    // A typed view of a typeless format: in its float format, if it has one
    // for shaders (`typeless_as_float`).
    // SAFETY: a buffer view's union member.
    let typed = window.is_none() && {
        let b = unsafe { desc.Anonymous.Buffer };
        b.StructureByteStride == 0 && b.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 == 0
    };
    if typed && let Some(float) = typeless_as_float(desc.Format) {
        desc.Format = float;
        #[cfg(feature = "diagnostics")]
        crate::nullviews::BUFFER_MADE[crate::nullviews::MADE_AS_FLOAT].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    let element = element_size(&desc);
    let format = desc.Format;
    // SAFETY: a buffer view's union member.
    let buffer = unsafe { &mut desc.Anonymous.Buffer };
    // The host buffer the view is made on: the copy, or for a typed view
    // not on an element of it, a buffer of the same bytes on the element's
    // grid where the copy has one (`Shadow::on_element`: title memory in
    // place, the fed heap), with its bytes.
    let mut on_grid: Option<(ID3D12Resource, u64)> = None;
    if window.is_none() {
        let mut start = offset;
        if element == 0 || offset % element != 0 {
            let grid = if element > 0 {
                shadow.on_element(address, element)
            } else {
                Err(BufferFailure::Refused)
            };
            let (grid, at_grid, bytes) = match grid {
                Ok(found) => found,
                Err(err) => {
                    // D3D12 Revised Create Views (`D3D12_SRV_DIMENSION_BUFFER_BYTE_OFFSET`):
                    // non-power-of-two 12-byte typed formats (`R32G32B32_*`) only require
                    // 4-byte channel alignment for `OffsetInBytes`, so off-element views
                    // (e.g. `offset=4160, element=12`) can be created safely via
                    // `ID3D12Device15::TryCreateShaderResourceView` without device removal.
                    if typed
                        && element == 12
                        && offset.is_multiple_of(4)
                        && matches!(
                            format,
                            DXGI_FORMAT_R32G32B32_FLOAT
                                | DXGI_FORMAT_R32G32B32_UINT
                                | DXGI_FORMAT_R32G32B32_SINT
                        )
                        && let Some(start_byte) = buffer
                            .FirstElement
                            .checked_mul(12)
                            .and_then(|b| offset.checked_add(b))
                    {
                        let width = shadow.host_shape().0;
                        if start_byte < width {
                            let room = (width - start_byte) / 12;
                            let count = u32::try_from(room)
                                .map_or(buffer.NumElements, |r| buffer.NumElements.min(r));
                            let size_bytes = u64::from(count) * 12;
                            if count > 0
                                && start_byte.saturating_add(size_bytes) <= width
                                && let Some(host) = host()
                                && try_byte_offset_srv(
                                    &host.device,
                                    &shadow.buffer,
                                    format,
                                    start_byte,
                                    size_bytes,
                                    at,
                                )
                            {
                                crate::shows::wrote(
                                    at,
                                    Some(&shadow.buffer),
                                    "as a 12-byte offset buffer view",
                                );
                                #[cfg(feature = "diagnostics")]
                                made_how(
                                    false,
                                    title_format,
                                    (
                                        structured.FirstElement,
                                        structured.NumElements,
                                        structured.StructureByteStride,
                                        title_raw,
                                    ),
                                    None,
                                    offset,
                                );
                                return Ok((None, 0));
                            }
                        }
                    }
                    once!(
                        offset,
                        element,
                        "buffer view: not on an element of its host copy, left null"
                    );
                    let why = match () {
                        () if element == 0 => w::REFUSED,
                        () if shadow.has_grids() => w::OFF_ELEMENT_NO_ALIAS,
                        () => w::OFF_ELEMENT,
                    };
                    left_null(why, false, address, len, element, buffer.FirstElement);
                    null_buffer(why);
                    return Err(err);
                }
            };
            #[cfg(feature = "diagnostics")]
            {
                use crate::nullviews::{BUFFER_MADE, MADE_ON_GRID, MADE_ON_GRID_12};
                BUFFER_MADE[MADE_ON_GRID].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                BUFFER_MADE[MADE_ON_GRID_12].fetch_add(u64::from(element == 12), std::sync::atomic::Ordering::Relaxed);
            }
            start = at_grid;
            on_grid = Some((grid, bytes));
        }
        let Some(first) = first_after_offset(buffer.FirstElement, start, element) else {
            once!(
                first = buffer.FirstElement,
                offset = start,
                element,
                "buffer view: element offset overflows, left null"
            );
            left_null(
                w::REFUSED,
                false,
                address,
                len,
                element,
                buffer.FirstElement,
            );
            null_buffer(w::REFUSED);
            return Err(BufferFailure::Refused);
        };
        buffer.FirstElement = first;
    }
    let width = on_grid.as_ref().map_or_else(|| shadow.host_shape().0, |g| g.1);
    let unit = if window.is_some() { 4 } else { element };
    if window.is_none() {
        buffer.NumElements = with_slack(buffer.NumElements, unit);
    }
    buffer.NumElements = elements_inside(buffer.FirstElement, buffer.NumElements, unit, width);
    let (first, count, stride) = (buffer.FirstElement, buffer.NumElements, buffer.StructureByteStride);
    let raw = buffer.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0;
    if count == 0 {
        // The title's view has no elements: it reads zeros and drops writes,
        // as the host's null view does. Not a refusal.
        left_null(w::NO_ELEMENTS, false, address, len, element, first);
        null_buffer(w::NO_ELEMENTS);
        once_debug!(
            format = desc.Format.0,
            first,
            raw,
            width,
            "buffer view: the title's view has no elements, left null"
        );
        return Err(BufferFailure::Refused);
    }
    if !buffer_srv_view_ok(desc.Format, buffer, width) {
        REFUSED_VIEWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let why = refusal(desc.Format, first, count, raw, unit, width);
        left_null(why, false, address, len, element, first);
        null_buffer(why);
        once!(
            format = desc.Format.0,
            first,
            count,
            stride,
            raw,
            width,
            "buffer view: the host would refuse it, left null"
        );
        return Err(BufferFailure::Refused);
    }
    // The console has no component mapping; one the host does not know is the default's.
    if desc.Shader4ComponentMapping != D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING {
        desc.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    }
    let host = host().ok_or(BufferFailure::Retry)?;
    let on_grid = on_grid.map(|g| g.0);
    // The bytes of an element, as `buffer_view_ok` took them.
    let bytes = match () {
        () if raw => 4,
        () if stride > 0 => u64::from(stride),
        () => crate::resource::element(desc.Format.0 as u32).map_or(0, |e| e.0),
    };
    if srv_exceeds_element_limit(&host.device, first, count, bytes) {
        REFUSED_VIEWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let why = if raw { w::RAW_REFUSED } else { w::REFUSED };
        left_null(why, false, address, len, bytes, first);
        null_buffer(why);
        return Err(BufferFailure::Refused);
    }
    if crate::byteviews::srv(&host.device, on_grid.as_ref().unwrap_or(&shadow.buffer), &desc, bytes, at).is_none() {
        REFUSED_VIEWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let why = if raw { w::RAW_REFUSED } else { w::REFUSED };
        left_null(why, false, address, len, element, first);
        null_buffer(why);
        return Err(BufferFailure::Refused);
    }
    #[cfg(feature = "diagnostics")]
    made_how(
        false,
        title_format,
        (structured.FirstElement, structured.NumElements, structured.StructureByteStride, title_raw),
        window.map(|w| w.2),
        offset,
    );
    Ok((on_grid, shift))
}

/// An unordered access view of title buffer memory at `address` (`len`
/// bytes) on its host copy, as [`buffer_srv`]; refused if the copy cannot be
/// written by shaders (upload memory).
/// shortcut: what shaders write stays in the host copy; title memory (and
/// so the CPU, and copies run on the CPU) does not see it.
fn buffer_uav(
    shadow: &Shadow,
    address: u64,
    len: u64,
    mut desc: D3D12_UNORDERED_ACCESS_VIEW_DESC,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) -> Result<(Kept, u32), BufferFailure> {
    use buffer_null as w;
    let flags = shadow.host_shape().1;
    if flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 == 0 {
        once!("unordered buffer view: shaders cannot write its host copy, left null");
        null_buffer(w::NOT_WRITABLE);
        return Err(BufferFailure::Refused);
    }
    #[cfg(feature = "diagnostics")]
    let title_format = desc.Format;
    // SAFETY: a buffer view's union member.
    #[cfg(feature = "diagnostics")]
    let title = unsafe { desc.Anonymous.Buffer };
    let format = desc.Format;
    // SAFETY: a buffer view's union member.
    let buffer = unsafe { &mut desc.Anonymous.Buffer };
    let title_raw = format == DXGI_FORMAT_R32_TYPELESS && buffer.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0;
    let element = if buffer.StructureByteStride > 0 {
        u64::from(buffer.StructureByteStride)
    } else if buffer.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0 {
        4
    } else {
        crate::resource::element(desc.Format.0 as u32).map_or(0, |(bytes, _)| bytes)
    };
    let offset = shadow.offset(address);
    // A structured view, or the title's raw view, as a raw view from the
    // 16 bytes at or below its bytes (see `raw_window`).
    let untyped = match () {
        () if title_raw => 4,
        () if format == DXGI_FORMAT_UNKNOWN => buffer.StructureByteStride,
        () => 0,
    };
    let window = raw_window(offset, buffer.FirstElement, buffer.NumElements, untyped);
    let shift = window.map_or(0, |w| w.2);
    if let Some((first, count, _)) = window {
        buffer.FirstElement = first;
        buffer.NumElements = count;
        buffer.StructureByteStride = 0;
        buffer.Flags = D3D12_BUFFER_UAV_FLAG_RAW;
    } else {
        if element == 0 || offset % element != 0 {
            once!(offset, element, "unordered buffer view: not on an element of its host copy, left null");
            left_null(w::OFF_ELEMENT, true, address, len, element, buffer.FirstElement);
            null_buffer(w::OFF_ELEMENT);
            return Err(BufferFailure::Refused);
        }
        let Some(first) = first_after_offset(buffer.FirstElement, offset, element) else {
            once!(
                first = buffer.FirstElement,
                offset,
                element,
                "unordered buffer view: element offset overflows, left null"
            );
            left_null(w::REFUSED, true, address, len, element, buffer.FirstElement);
            null_buffer(w::REFUSED);
            return Err(BufferFailure::Refused);
        };
        buffer.FirstElement = first;
    }
    buffer.CounterOffsetInBytes = 0;
    let width = shadow.host_shape().0;
    let unit = if window.is_some() { 4 } else { element };
    if window.is_none() {
        buffer.NumElements = with_slack(buffer.NumElements, unit);
    }
    buffer.NumElements = elements_inside(buffer.FirstElement, buffer.NumElements, unit, width);
    let (first, count, stride) = (buffer.FirstElement, buffer.NumElements, buffer.StructureByteStride);
    let raw = buffer.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0;
    if window.is_some() {
        // (Left out at first: every structured unordered access view was then
        // refused by `buffer_view_ok` and left null.)
        desc.Format = DXGI_FORMAT_R32_TYPELESS;
    }
    if count == 0 {
        // The title's view has no elements: it reads zeros and drops writes,
        // as the host's null view does. Not a refusal.
        left_null(w::NO_ELEMENTS, true, address, len, element, first);
        null_buffer(w::NO_ELEMENTS);
        once_debug!(
            format = desc.Format.0,
            first,
            raw,
            width,
            "unordered buffer view: the title's view has no elements, left null"
        );
        return Err(BufferFailure::Refused);
    }
    if !buffer_uav_view_ok(desc.Format, buffer, width) {
        REFUSED_VIEWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let why = refusal(desc.Format, first, count, raw, unit, width);
        left_null(why, true, address, len, element, first);
        null_buffer(why);
        once!(
            format = desc.Format.0,
            first,
            count,
            stride,
            raw,
            width,
            "unordered buffer view: the host would refuse it, left null"
        );
        return Err(BufferFailure::Refused);
    }
    let host = host().ok_or(BufferFailure::Retry)?;
    // SAFETY: a live buffer and a slot of our heap.
    unsafe {
        host.device
            .CreateUnorderedAccessView(&shadow.buffer, None::<&ID3D12Resource>, Some(&desc), at)
    };
    crate::shows::wrote(at, Some(&shadow.buffer), "as an unordered buffer view");
    #[cfg(feature = "diagnostics")]
    made_how(
        true,
        title_format,
        (title.FirstElement, title.NumElements, title.StructureByteStride, title_raw),
        window.map(|w| w.2),
        offset,
    );
    Ok((Some(shadow.buffer.clone()), shift))
}

/// Whether the mips and slices a view names are ones `texture` has.
/// `words` is the view's description in the host's layout, `at` the dword
/// its union starts on (4 for a shader view, 2 for an unordered access
/// view), `unordered` which of the two it is. The console takes a view of
/// a mip its texture does not have; the host makes a view of memory that
/// is not the texture's, and a shader that reads or writes through it
/// stops the card (under vkd3d-proton an MMU fault and a submission that
/// never ends; breadcrumbs named a dispatch of CS_MinMaxDilate5x5 with
/// seven unordered access views of two 128x512 textures).
pub(crate) fn in_texture(texture: &ID3D12Resource, words: &[u32; 10], at: usize, unordered: bool) -> bool {
    // SAFETY: a live resource.
    in_texture_desc(&unsafe { texture.GetDesc() }, words, at, unordered)
}

/// [`in_texture`] of a texture of description `d`.
fn in_texture_desc(d: &D3D12_RESOURCE_DESC, words: &[u32; 10], at: usize, unordered: bool) -> bool {
    let mips = u32::from(d.MipLevels).max(1);
    let depth = u32::from(d.DepthOrArraySize).max(1);
    let within = |first: u32, count: u32, of: u32| first < of && (count == u32::MAX || (count > 0 && count <= of - first));
    let dimension = words[1];
    let ok = if unordered {
        let mip = words[at];
        match dimension {
            // Texture1D, Texture2D.
            2 | 4 => mip < mips,
            // Their arrays.
            3 | 5 => mip < mips && within(words[at + 1], words[at + 2], depth),
            // Texture3D: slices of the mip.
            8 => mip < mips && within(words[at + 1], words[at + 2], (depth >> mip.min(31)).max(1)),
            _ => true,
        }
    } else {
        match dimension {
            // Texture1D, Texture2D, Texture3D, a cube.
            2 | 4 | 8 | 9 => within(words[at], words[at + 1], mips),
            // Texture1D and Texture2D arrays.
            3 | 5 => within(words[at], words[at + 1], mips) && within(words[at + 2], words[at + 3], depth),
            // TextureCubeArray: First2DArrayFace + 6 * NumCubes within depth.
            10 => {
                within(words[at], words[at + 1], mips)
                    && words[at + 2] < depth
                    && words[at + 3] > 0
                    && u64::from(words[at + 3]) * 6 <= u64::from(depth - words[at + 2])
            }
            _ => true,
        }
    };
    if !ok {
        static LOGGED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 64 {
            tracing::warn!(
                unordered,
                view = ?words,
                width = d.Width,
                height = d.Height,
                depth_or_array = d.DepthOrArraySize,
                mips = d.MipLevels,
                format = d.Format.0,
                "texture view: of a mip or slice its host texture does not have, left null"
            );
        }
    }
    ok
}

/// A view's description as dwords.
pub(crate) fn view_words<T>(desc: &T) -> [u32; 10] {
    let mut words = [0u32; 10];
    let n = std::mem::size_of::<T>().min(40);
    // SAFETY: plain data of at most 40 bytes copied into ten dwords.
    unsafe { std::ptr::copy_nonoverlapping(std::ptr::from_ref(desc).cast::<u8>(), words.as_mut_ptr().cast::<u8>(), n) };
    words
}

/// The last byte a buffer SRV created by element (`CreateShaderResourceView`,
/// without `D3D12_OPTIONS22.CreateByteOffsetViewsSupported`) may end at on
/// Microsoft's runtime (measured: `0xFFFF_FFC0` is accepted, `0xFFFF_FFF0`
/// removes the device; vkd3d-proton under Wine accepts any offset).
const ELEMENT_SRV_LIMIT: u64 = 0xFFFF_FFC0;

#[repr(C)]
struct ByteOffsetDesc {
    format: DXGI_FORMAT,
    dimension: D3D12_SRV_DIMENSION,
    mapping: u32,
    offset: u64,
    size: u64,
    stride: u32,
    flags: D3D12_BUFFER_SRV_FLAGS,
}
const _: () = assert!(size_of::<ByteOffsetDesc>() == size_of::<D3D12_SHADER_RESOURCE_VIEW_DESC>());

type TryCreateByteOffsetSrv = unsafe extern "system" fn(
    *mut std::ffi::c_void,
    *mut std::ffi::c_void,
    *const ByteOffsetDesc,
    D3D12_CPU_DESCRIPTOR_HANDLE,
) -> windows::core::HRESULT;

struct ByteOffsetSupport {
    device: windows::core::IUnknown,
    create: TryCreateByteOffsetSrv,
}
// SAFETY: a D3D12 device is free-threaded.
unsafe impl Send for ByteOffsetSupport {}
// SAFETY: as above.
unsafe impl Sync for ByteOffsetSupport {}

/// Cached `ID3D12Device15::TryCreateShaderResourceView` support check
/// (`D3D12_OPTIONS22.CreateByteOffsetViewsSupported`), none with
/// `XIAOHU_BYTE_VIEWS=0`: views by element are then held to their 4 GiB too.
fn by_offset_support(device: &ID3D12Device) -> Option<&'static ByteOffsetSupport> {
    use std::ffi::c_void;
    use std::sync::OnceLock;
    use windows::core::{GUID, IUnknown, Interface};

    const DEVICE15: GUID = GUID::from_u128(0x76cff76f_1e9b_4450_8cdc_34f1af788e5b);
    const OPTIONS22: D3D12_FEATURE = D3D12_FEATURE(65);

    static BY_OFFSET: OnceLock<Option<ByteOffsetSupport>> = OnceLock::new();
    BY_OFFSET
        .get_or_init(|| {
            if crate::byteviews::off() {
                return None;
            }
            let mut options = [0i32; 4];
            // SAFETY: writes `options` of the given size.
            let asked = unsafe {
                device.CheckFeatureSupport(
                    OPTIONS22,
                    options.as_mut_ptr().cast(),
                    size_of_val(&options) as u32,
                )
            };
            if asked.is_err() || options[1] == 0 {
                return None;
            }
            let mut raw: *mut c_void = std::ptr::null_mut();
            // SAFETY: live device; `raw` receives a new reference on success.
            let dev15 = unsafe { device.query(&DEVICE15, &mut raw) }
                .ok()
                .ok()
                .filter(|()| !raw.is_null())
                // SAFETY: `query` returned a valid `IUnknown` reference.
                .map(|()| unsafe { IUnknown::from_raw(raw) })?;
            let index = size_of::<ID3D12Device14_Vtbl>() / size_of::<usize>() + 2;
            // SAFETY: `ID3D12Device15` adds `TryCreateShaderResourceView` at `index`.
            let create = unsafe { *(*dev15.as_raw().cast::<*const TryCreateByteOffsetSrv>()).add(index) };
            Some(ByteOffsetSupport { device: dev15, create })
        })
        .as_ref()
}

/// Pure check for whether a buffer SRV created by element exceeds Microsoft's
/// 4 GiB limit (`0xFFFF_FFC0`) on Windows when `D3D12_OPTIONS22` byte-offset
/// views are unavailable.
const fn exceeds_element_srv_limit(
    first: u64,
    count: u32,
    element: u64,
    has_byte_offset_views: bool,
    on_wine: bool,
) -> bool {
    if element == 0 || has_byte_offset_views || on_wine {
        return false;
    }
    first.saturating_add(count as u64).saturating_mul(element) > ELEMENT_SRV_LIMIT
}

/// Validates a D3D12 raw buffer SRV/UAV (`DXGI_FORMAT_R32_TYPELESS`, `FLAG_RAW`)
/// byte range and returns `(FirstElement, NumElements)` in 4-byte dwords.
///
/// D3D12 requires `FirstElement` to be 16-byte aligned (`D3D12_RAW_UAV_SRV_BYTE_ALIGNMENT`),
/// `NumElements >= 1`, and the range not to exceed the buffer's `Width`.
fn raw_view_elements(offset: u64, len: u64, width: Option<u64>) -> Option<(u64, u32)> {
    if !offset.is_multiple_of(16) {
        return None;
    }
    let avail = match width {
        Some(w) => {
            if offset >= w {
                return None;
            }
            len.min(w - offset)
        }
        None => len,
    };
    let elements = avail / 4;
    if elements == 0 {
        return None;
    }
    Some((offset / 4, elements.min(u64::from(u32::MAX)) as u32))
}

/// Returns `true` (and logs once) when a buffer SRV would end past 4 GiB on a
/// Windows device without `D3D12_OPTIONS22` byte-offset views, so callers make
/// a null SRV instead of removing the device.
fn srv_exceeds_element_limit(device: &ID3D12Device, first: u64, count: u32, element: u64) -> bool {
    // Fast arithmetic check (`XIAOHU_DESC_MAKE_FAST`): when the end fits within
    // Microsoft's 4 GiB element limit (99.9%+ of views), `exceeds_element_srv_limit`
    // is guaranteed `false` without touching `by_offset_support` or `on_wine` `OnceLock`s.
    if crate::perf_flags::desc_make_fast()
        && (element == 0
            || first
                .saturating_add(u64::from(count))
                .saturating_mul(element)
                <= ELEMENT_SRV_LIMIT)
    {
        return false;
    }
    let over = exceeds_element_srv_limit(
        first,
        count,
        element,
        by_offset_support(device).is_some(),
        crate::host::on_wine(),
    );
    if over {
        let end = first.saturating_add(u64::from(count)).saturating_mul(element);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                end = format_args!("{end:#x}"),
                first,
                count,
                element,
                "buffer view by element ending past 4 GiB (no byte offset views on this device): made null (said once)"
            );
        });
    }
    over
}

/// Creates a typed buffer SRV at an arbitrary byte `offset` and byte `size`
/// using `ID3D12Device15::TryCreateShaderResourceView`
/// (`D3D12_SRV_DIMENSION_BUFFER_BYTE_OFFSET`, `D3D12_OPTIONS22.CreateByteOffsetViewsSupported`).
/// Returns `true` only if the device supports byte-offset views and creation
/// succeeded (refusals return an error HRESULT instead of removing the device).
fn try_byte_offset_srv(
    device: &ID3D12Device,
    buffer: &ID3D12Resource,
    format: DXGI_FORMAT,
    offset: u64,
    size: u64,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) -> bool {
    use windows::core::Interface;

    const BYTE_OFFSET: D3D12_SRV_DIMENSION = D3D12_SRV_DIMENSION(12);

    let Some(by_offset) = by_offset_support(device) else {
        return false;
    };
    let desc = ByteOffsetDesc {
        format,
        dimension: BYTE_OFFSET,
        mapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        offset,
        size,
        stride: 0,
        flags: D3D12_BUFFER_SRV_FLAG_NONE,
    };
    // SAFETY: live device, live buffer, valid descriptor slot.
    unsafe { (by_offset.create)(by_offset.device.as_raw(), buffer.as_raw(), &desc, at) }.is_ok()
}

/// Whether the host supports casting a fully typed texture to another
/// compatible format in its DXGI format family
/// (`D3D12_FEATURE_DATA_D3D12_OPTIONS3::CastingFullyTypedFormatSupported`).
fn casting_fully_typed() -> bool {
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        let Some(host) = host() else { return false };
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS3::default();
        // SAFETY: plain feature query into a struct of its size.
        let ok = unsafe {
            host.device
                .CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS3,
                    (&raw mut options).cast(),
                    size_of_val(&options) as u32,
                )
                .is_ok()
        };
        let supported = ok && options.CastingFullyTypedFormatSupported.as_bool();
        tracing::info!(
            supported,
            "format views: casting fully typed sRGB/UNORM texture views (D3D12_OPTIONS3)"
        );
        supported
    })
}

/// Whether `a` and `b` are a same-family linear UNORM / sRGB format pair.
fn srgb_unorm_pair(a: u32, b: u32) -> bool {
    const PAIRS: [(u32, u32); 7] = [
        (28, 29), // R8G8B8A8_UNORM <-> R8G8B8A8_UNORM_SRGB
        (71, 72), // BC1_UNORM <-> BC1_UNORM_SRGB
        (74, 75), // BC2_UNORM <-> BC2_UNORM_SRGB
        (77, 78), // BC3_UNORM <-> BC3_UNORM_SRGB
        (87, 91), // B8G8R8A8_UNORM <-> B8G8R8A8_UNORM_SRGB
        (88, 93), // B8G8R8X8_UNORM <-> B8G8R8X8_UNORM_SRGB
        (98, 99), // BC7_UNORM <-> BC7_UNORM_SRGB
    ];
    PAIRS.iter().any(|&(u, s)| (a == u && b == s) || (a == s && b == u))
}

/// Whether the host can make a shader (or unordered access) view of
/// `texture` in `format` (none: the texture's own). The console allows any
/// view; the host refuses (and removes the device for) views without the
/// resource's permission, of typed depth, and in another format than a
/// typed resource's. A view in a format the texture was made castable to
/// (`casts`, `crate::formatviews`) keeps it. A same-family sRGB/UNORM SRV
/// of a typed texture without an explicit castable list keeps its format
/// when `D3D12_OPTIONS3::CastingFullyTypedFormatSupported` is true. Any
/// other view of a typed texture in another format of its family takes the
/// texture's format.
fn fits(texture: &ID3D12Resource, format: Option<&mut DXGI_FORMAT>, unordered: bool, casts: &[u32]) -> bool {
    // SAFETY: a live resource.
    fits_desc(&unsafe { texture.GetDesc() }, format, unordered, casts)
}

/// [`fits`] for a texture of description `d`.
fn fits_desc(d: &D3D12_RESOURCE_DESC, mut format: Option<&mut DXGI_FORMAT>, unordered: bool, casts: &[u32]) -> bool {
    use crate::resource::{DEPTH_FORMATS, family};
    let allowed = if unordered {
        d.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 != 0
    } else {
        d.Flags.0 & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE.0 == 0
    };
    let own = d.Format.0 as u32;
    if !allowed || DEPTH_FORMATS.iter().any(|&(typed, _)| typed == own) {
        if unordered {
            crate::resource::DEPTH_UNORDERED[3].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        once!(
            unordered,
            format = own,
            flags = d.Flags.0,
            "texture view: the host does not allow it for its texture, not made"
        );
        return false;
    }
    // Every family has more than one format, its typeless one first.
    let typeless = family(own) == own && family(own + 1) == own;
    if let Some(format) = format.as_deref_mut()
        && unordered
        && let Some(&(_, linear)) = crate::resource::SRGB
            .iter()
            .find(|&&(s, _)| s == format.0 as u32)
    {
        format.0 = linear as i32;
    }
    let view = format.as_ref().map_or(0, |f| f.0 as u32);
    let view = if own == 39 {
        let mapped = crate::resource::depth_view_cast_for(view, crate::resource::depth16_as_32());
        if mapped != view
            && let Some(fmt) = format.as_deref_mut()
        {
            fmt.0 = mapped as i32;
        }
        mapped
    } else {
        view
    };
    if view == 0 {
        return !typeless && stores(own, unordered);
    }
    if view != own && casts.contains(&view) {
        return stores(view, unordered);
    }
    // A view of a target whose format the host refuses, in the title's
    // format: in the stand-in the host copy has.
    if view != own && crate::resource::target_format(view) == own {
        if let Some(format) = format {
            *format = d.Format;
        }
        return stores(own, unordered);
    }
    if family(view) != family(own) {
        crate::formatviews::add(crate::formatviews::N::OtherFamily, 1);
        once!(view, own, "texture view: its format is of another family than its texture's, not made");
        return false;
    }
    if let Some(format) = format
        && !typeless
    {
        // Preserve sRGB <-> UNORM views on fully typed textures (when no
        // `pCastableFormats` list restricts casting) so albedo/paint textures
        // keep their hardware gamma conversion instead of crushing to black.
        if !unordered && casts.is_empty() && view != own && srgb_unorm_pair(own, view) && casting_fully_typed() {
            return stores(view, unordered);
        }
        #[cfg(feature = "diagnostics")]
        if view != own {
            crate::formatviews::same_family(own, view);
        }
        *format = d.Format;
        return stores(own, unordered);
    }
    stores(view, unordered)
}

/// Probes whether the active host device supports typed UAVs for DXGI `format`.
/// A missing device or failed query leaves the format unknown for a later retry.
fn query_typed_store(format: u32) -> Option<bool> {
    typed_store_support(host()?.format_support(format))
}

fn typed_store_support(flags: Option<D3D12_FORMAT_SUPPORT1>) -> Option<bool> {
    Some(flags?.0 & D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0 != 0)
}

macro_rules! typed_store_slot {
    ($slot:expr, $probe:expr) => {{
        use std::sync::atomic::Ordering::Relaxed;
        let slot = $slot;
        // The byte is the entire result. No other data is published.
        match slot.load(Relaxed) {
            2 => true,
            1 => false,
            _ => match $probe {
                Some(ok) => {
                    // A concurrent successful probe may have won during the driver call.
                    match slot.compare_exchange(0, if ok { 2 } else { 1 }, Relaxed, Relaxed) {
                        Ok(_) => ok,
                        Err(winner) => winner == 2,
                    }
                }
                None => false,
            },
        }
    }};
}

/// Cache lookup/population for [`typed_store`]:
/// when `fast` is true (`XIAOHU_OPT_DRAW_BIND=1`), `fast_table` stores `0`
/// (unknown), `1` (false), or `2` (true) for DXGI formats `<= 192` and
/// `overflow` handles formats `> 192`, probing off-lock in both paths.
/// Legacy mode uses its own vector for every format. Both vectors
/// publish the first successful result and never hold a lock across a probe.
fn typed_store_with(
    format: u32,
    fast: bool,
    fast_table: &[std::sync::atomic::AtomicU8; 193],
    overflow: &Mutex<Vec<(u32, bool)>>,
    legacy: &Mutex<Vec<(u32, bool)>>,
    probe: impl FnOnce(u32) -> Option<bool>,
) -> bool {
    if fast && let Some(slot) = fast_table.get(format as usize) {
        return typed_store_slot!(slot, probe(format));
    }
    let cache = if fast { overflow } else { legacy };
    {
        let known = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&(_, ok)) = known.iter().find(|(f, _)| *f == format) {
            return ok;
        }
    }
    let Some(ok) = probe(format) else {
        return false;
    };
    let mut known = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&(_, existing)) = known.iter().find(|(f, _)| *f == format) {
        return existing;
    }
    known.push((format, ok));
    ok
}

/// Whether the host supports typed unordered access views in `format`.
fn typed_store(format: u32) -> bool {
    static FAST: [std::sync::atomic::AtomicU8; 193] = [const { std::sync::atomic::AtomicU8::new(0) }; 193];
    static OVERFLOW: Mutex<Vec<(u32, bool)>> = Mutex::new(Vec::new());
    static LEGACY: Mutex<Vec<(u32, bool)>> = Mutex::new(Vec::new());
    typed_store_with(
        format,
        crate::perf_flags::opt_draw_bind(),
        &FAST,
        &OVERFLOW,
        &LEGACY,
        query_typed_store,
    )
}

/// Whether an unordered view in `format` can be made (any other view can):
/// a host without typed stores to that format removes the device for one
/// (NVIDIA and B5G5R5A1_UNORM: DXGI_ERROR_INVALID_CALL). Such a view is null
/// instead: its writes are dropped.
fn stores(format: u32, unordered: bool) -> bool {
    if !unordered || typed_store(format) {
        return true;
    }
    once!(format, "unordered texture view: in a format the host cannot store, its writes are dropped");
    false
}

/// The title's unordered access view of a depth texture, as a view of the
/// texture's colour twin `twin` ([`crate::resource::Twin`]): the same mip
/// and slices, in the colour format of the twin's family for a depth or
/// typeless format (R16_UNORM for 16-bit depth, R32_FLOAT for 32-bit; the
/// bits are the same). Without a description: mip 0 of every slice.
/// The twin of a stencil plane (R8) stands for the views of that plane
/// only, which become R8_UINT views of its one plane; `None` for a view of
/// the depth plane, which the twin does not stand for. The depth plane has
/// a twin of its own, viewed as a depth texture's without stencil: a view
/// in the format of the depth plane of a depth-stencil format (21, 46)
/// takes the twin's colour format too.
fn twin_uav(
    twin: &ID3D12Resource,
    desc: Option<&D3D12_UNORDERED_ACCESS_VIEW_DESC>,
) -> Option<D3D12_UNORDERED_ACCESS_VIEW_DESC> {
    // SAFETY: a live resource.
    let d = unsafe { twin.GetDesc() };
    let mut desc = desc.cloned().unwrap_or_else(|| {
        let mut all = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        if d.DepthOrArraySize > 1 {
            all.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2DARRAY;
            all.Anonymous.Texture2DArray = D3D12_TEX2D_ARRAY_UAV {
                ArraySize: u32::from(d.DepthOrArraySize),
                ..Default::default()
            };
        }
        all
    });
    // A stencil plane's twin (R8 typeless, 60): the title's view is of the
    // stencil plane if it names plane 1 or a stencil view format (22, 47).
    if d.Format.0 == 60 {
        let mut plane = 0;
        match desc.ViewDimension {
            D3D12_UAV_DIMENSION_TEXTURE2D => {
                // SAFETY: the member the dimension names.
                let mut view = unsafe { desc.Anonymous.Texture2D };
                plane = std::mem::take(&mut view.PlaneSlice);
                desc.Anonymous.Texture2D = view;
            }
            D3D12_UAV_DIMENSION_TEXTURE2DARRAY => {
                // SAFETY: the member the dimension names.
                let mut view = unsafe { desc.Anonymous.Texture2DArray };
                plane = std::mem::take(&mut view.PlaneSlice);
                desc.Anonymous.Texture2DArray = view;
            }
            _ => {}
        }
        if plane != 1 && !matches!(desc.Format.0, 22 | 47) {
            return None;
        }
        desc.Format.0 = 62;
        return Some(desc);
    }
    // None, typeless and depth formats (R16: 0, 53, 55; R32: 0, 39, 40),
    // and those of a depth-stencil format's depth plane (19 to 21, 44 to
    // 46), for the twin of such a plane.
    desc.Format.0 = match (desc.Format.0, d.Format.0) {
        (0 | 53 | 55 | 19..=21 | 44..=46, 53) => 56,
        (0 | 39 | 40 | 19..=21 | 44..=46, 39) => 41,
        (53 | 55, 39) if crate::resource::depth16_as_32() => 41,
        (f, 39) if crate::resource::depth16_as_32() => {
            crate::resource::depth_view_cast_for(f as u32, true) as i32
        }
        (other, _) => other,
    };
    Some(desc)
}

/// The planes of a depth texture (`crate::twin_late::STENCIL`, `DEPTH`) whose
/// twin the title's unordered access view `desc` shows: by the rule its host
/// view is made with.
pub(crate) fn twin_planes(twin: &crate::resource::Twin, desc: Option<&[u32; 10]>) -> u8 {
    if twin.plane.is_none() {
        return crate::twin_late::BOTH;
    }
    let desc = desc.map(uav_desc);
    if twin_uav(&twin.colour.texture, desc.as_ref()).is_some() {
        crate::twin_late::STENCIL
    } else {
        crate::twin_late::DEPTH
    }
}

/// The bytes of the host's constant buffer view for a title's of `size`:
/// whole 256s, and at most the 64 KiB a shader can index. The host removes
/// the device for a larger view, and the title's heap holds such sizes in
/// slots it does not use.
fn constant_bytes(size: u32) -> u32 {
    const LARGEST: u32 = 64 << 10;
    size.min(LARGEST).next_multiple_of(256)
}

/// The host's constant buffer view description for `(address, size)` mapped
/// to `gpu`: a null CBV (`BufferLocation == 0, SizeInBytes == 0`) when either
/// `address` or `size` is zero so D3D12 never receives a non-null zero-size CBV.
fn constant_view_desc(address: u64, size: u32, gpu: u64) -> D3D12_CONSTANT_BUFFER_VIEW_DESC {
    if address == 0 || size == 0 {
        D3D12_CONSTANT_BUFFER_VIEW_DESC::default()
    } else {
        D3D12_CONSTANT_BUFFER_VIEW_DESC {
            BufferLocation: gpu,
            SizeInBytes: constant_bytes(size),
        }
    }
}

/// A sampler's record in a heap of views: the title's view heap lies in
/// its frame allocator memory, so a slot can hold a sampler record left
/// from earlier use. D3D12 allows `CreateSampler` only in a sampler heap;
/// on AMD (RX 9070 XT) it writes over a CPU descriptor entry in a
/// GPU-invisible heap, and the later copy faults. A sampler is never read
/// through a view-heap slot, so give a null view there instead (default ON
/// everywhere; explicit `XIAOHU_AMD_SAMPLER_GUARD=0` disables).
fn sampler_in_views(view: &View, place: &'static str) -> bool {
    if !matches!(view, View::Sampler(_) | View::ConsoleSampler(_)) {
        return false;
    }
    if !crate::amdgen::amd_sampler_guard() {
        return false;
    }
    static SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seen = SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if seen <= 16 || seen.is_power_of_two() {
        tracing::warn!(seen, place, "a sampler's record in a heap of views: a null view there instead");
    }
    true
}

/// Makes the host descriptor for `view` at `at`: the host resource it
/// views, and for a raw buffer view the bytes by which it begins before
/// the title's view (`raw_window`; 0 for any other view), which the slot's
/// entry in its heap's table of shifts must say ([`HostHeap::set_shift`]);
/// or `None` if it cannot.

pub(super) fn make(view: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> Option<(Kept, u32)> {
    let _call = xiaohu_core::host_call::enter(xiaohu_core::host_call::HostCall::CreateDescriptorView);
    make_with_buffer_ext(view, at, None, false, &mut None, |address, len, unordered| {
        resolve_buffer_slot(None, address, len, unordered && crate::draw::shader_stores(), find_buffer)
    })
    .0
}

/// Preselection already evicted writable overlaps before lookup. Only the
/// same extent can reuse that result, including a lookup that found no copy.
fn resolve_buffer_slot<T>(
    selected: Option<((u64, u64), Option<T>)>,
    address: u64,
    len: u64,
    writable: bool,
    find: impl FnOnce(u64, u64) -> Option<T>,
) -> Option<T> {
    match selected {
        Some((sel_extent, wanted)) if sel_extent == (address, len) => wanted,
        _ => {
            if writable {
                crate::bufobj::shader_writes(address, len);
            }
            find(address, len)
        }
    }
}

/// [`make`] returning the [`PrefoundBuffer`] resolved during buffer-view creation
/// so `stage::Mine::frame` and `stage::make_kept` do not run `shadow::found` a
/// second time (`XIAOHU_DESC_MAKE_FAST`).
pub(super) fn make_with_buffer_for_stage(
    view: &View,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) -> (Option<(Kept, u32)>, Option<PrefoundBuffer>) {
    let _call = xiaohu_core::host_call::enter(xiaohu_core::host_call::HostCall::CreateDescriptorView);
    make_with_buffer_ext(view, at, None, true, &mut None, |address, len, unordered| {
        resolve_buffer_slot(None, address, len, unordered && crate::draw::shader_stores(), find_buffer)
    })
}

fn make_with_buffer_ext(
    view: &View,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    extent: Option<(u64, u64)>,
    capture_buffer: bool,
    failure: &mut Option<BufferFailure>,
    find: impl FnOnce(u64, u64, bool) -> Option<crate::shadow::Found>,
) -> (Option<(Kept, u32)>, Option<PrefoundBuffer>) {
    let Some(host) = host() else {
        return (None, None);
    };
    let device = &host.device;
    let buffer_srv_or_uav = |unordered: bool,
                             address: u64,
                             len: u64,
                             range: Option<(u64, u64)>,
                             srv_override: Option<D3D12_SHADER_RESOURCE_VIEW_DESC>,
                             uav_override: Option<D3D12_UNORDERED_ACCESS_VIEW_DESC>,
                             words: &[u32; 10]| {
        let Some(shadow) = find(address, len, unordered) else {
            null_buffer(buffer_null::NO_COPY);
            let prefound = capture_buffer.then_some(PrefoundBuffer {
                range,
                extent: (address, len),
                found: None,
            });
            return (None, prefound);
        };
        let made = if unordered {
            buffer_uav(&shadow, address, len, uav_override.unwrap_or_else(|| uav_desc(words)), at)
        } else {
            buffer_srv(&shadow, address, len, srv_override.unwrap_or_else(|| srv_desc(words)), at)
        };
        let made = made.map_err(|why| *failure = Some(why)).ok();
        let prefound = capture_buffer.then_some(PrefoundBuffer {
            range,
            extent: (address, len),
            found: Some(shadow),
        });
        (made, prefound)
    };
    match view {
        &View::Constant(address, size) => {
            if address == 0 || size == 0 {
                let desc = constant_view_desc(address, size, 0);
                // SAFETY: a slot of our heap; a zero location and size make a null CBV.
                unsafe { device.CreateConstantBufferView(Some(&desc), at) };
                crate::shows::wrote(at, None, "null");
                return (Some((None, 0)), None);
            }
            let Some(shadow) = find_in_list(address, u64::from(size)) else {
                return (None, None);
            };
            let gpu = shadow.gpu(address);
            if gpu % 256 != 0 {
                once!(
                    address = format_args!("{address:#x}"),
                    "constant view: not on 256 bytes on the host, not made"
                );
                return (None, None);
            }
            let desc = constant_view_desc(address, size, gpu);
            // SAFETY: a slot of our heap; the range lies in the host copy.
            unsafe { device.CreateConstantBufferView(Some(&desc), at) };
            crate::shows::wrote(at, Some(&shadow.buffer), "as a constant view");
            (Some((Some(shadow.buffer.clone()), 0)), None)
        }
        View::Shader(resource, desc) => {
            let resource = *resource as crate::object::This;
            if let Some(copy) = crate::resource::host_copy(resource) {
                let texture = &copy.texture;
                // The title's views of textures with a stencil plane, as it
                // describes them (format, dimension, component mapping, a
                // pad, then first level, levels, plane): each distinct one
                // once. They say how its shaders read the stencil plane
                // (the lighting takes each pixel's material class and its
                // "inside a room" bit from it).
                #[cfg(feature = "diagnostics")]
                {
                    // SAFETY: a live resource.
                    let own = unsafe { texture.GetDesc() }.Format.0;
                    if matches!(own, 19..=22 | 44..=47) {
                        static SEEN: Mutex<Vec<(i32, Option<[u32; 10]>)>> = Mutex::new(Vec::new());
                        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
                        if seen.len() < 64 && !seen.contains(&(own, *desc)) {
                            seen.push((own, *desc));
                            tracing::debug!(
                                ?resource,
                                texture_format = own,
                                view = ?desc,
                                "shader view: of a depth-stencil texture"
                            );
                        }
                    }
                }
                let mut desc = desc.as_ref().map(srv_desc);
                if !fits(texture, desc.as_mut().map(|d| &mut d.Format), false, copy.casts()) {
                    return (None, None);
                }
                if let Some(d) = &desc
                    && !in_texture(texture, &view_words(d), 4, false)
                {
                    return (None, None);
                }
                // SAFETY: a live texture and a slot of our heap.
                unsafe {
                    device.CreateShaderResourceView(
                        texture,
                        desc.as_ref().map(std::ptr::from_ref),
                        at,
                    )
                };
                crate::shows::wrote(at, Some(texture), "as a shader view of an object");
                (Some((Some(texture.clone()), 0)), None)
            } else if let (Some((data, len)), Some(desc)) =
                (crate::resource::buffer_bytes(resource), desc)
            {
                buffer_srv_or_uav(false, data as u64, len, None, None, None, desc)
            } else {
                (None, None)
            }
        }
        View::Unordered(resource, _counter, desc) => {
            let resource = *resource as crate::object::This;
            let Some(texture) = crate::resource::host_resource(resource) else {
                return match (crate::resource::buffer_bytes(resource), desc) {
                    (Some((data, len)), Some(desc)) => {
                        buffer_srv_or_uav(true, data as u64, len, None, None, None, desc)
                    }
                    _ => (None, None),
                };
            };
            // The first such views of depth textures are logged as the
            // title describes them (format, dimension, then mip, slices and
            // plane): they say which planes shaders write, and as what.
            if crate::resource::depth_and_unordered(resource) {
                static LOGGED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                if LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 512 {
                    tracing::debug!(
                        ?resource,
                        view = ?desc,
                        "unordered texture view: of a depth texture"
                    );
                }
            }
            let mut desc = desc.as_ref().map(uav_desc);
            // A depth texture's unordered access is its colour twin's: the
            // host gives a depth texture none.
            let twin = crate::resource::twin_resource(resource)
                .and_then(|twin| Some((twin, twin_uav(twin, desc.as_ref())?)))
                // A view of the depth plane of a texture with a stencil
                // plane: of that plane's own twin.
                .or_else(|| {
                    let twin = crate::resource::twin_plane_resource(resource)?;
                    Some((twin, twin_uav(twin, desc.as_ref())?))
                });
            let texture = match twin {
                Some((twin, view)) => {
                    desc = Some(view);
                    twin
                }
                None => texture,
            };
            if !fits(texture, desc.as_mut().map(|d| &mut d.Format), true, &[]) {
                return (None, None);
            }
            if let Some(d) = &desc
                && !in_texture(texture, &view_words(d), 2, true)
            {
                return (None, None);
            }
            // SAFETY: a live texture and a slot of our heap.
            unsafe {
                device.CreateUnorderedAccessView(
                    texture,
                    None::<&ID3D12Resource>,
                    desc.as_ref().map(std::ptr::from_ref),
                    at,
                )
            };
            crate::shows::wrote(at, Some(texture), "as an unordered view of an object");
            (Some((Some(texture.clone()), 0)), None)
        }
        View::Sampler(words) => {
            // SAFETY: 13 words in the host's layout.
            let mut desc = unsafe {
                std::ptr::from_ref(words)
                    .cast::<D3D12_SAMPLER_DESC>()
                    .read_unaligned()
            };
            crate::sampler::apply_aniso_16_desc(&mut desc);
            // SAFETY: a slot of our sampler heap.
            unsafe { device.CreateSampler(&desc, at) };
            (Some((None, 0)), None)
        }
        View::ConsoleSampler(words) => {
            let aniso_point_mip =
                crate::perf_flags::sampler_sanitize() && crate::sampler::aniso_point_mip(device);
            let desc = crate::sampler::console(words, aniso_point_mip);
            // SAFETY: a slot of our sampler heap.
            unsafe { device.CreateSampler(&desc, at) };
            (Some((None, 0)), None)
        }
        View::Placed(unordered, resource, desc) => {
            const BUFFER: u32 = 1;
            if crate::perf_flags::desc_make_fast() && resource[0] == BUFFER {
                // Fast placed-buffer path (`XIAOHU_DESC_MAKE_FAST`):
                // `texevents::takes` and `placed_texture_with` always return false/None
                // for `resource[0] == BUFFER`; decode `srv_desc`/`uav_desc` once instead
                // of twice and short-circuit `shadow::view_extent` inside the fed heap.
                let base = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                let width = u64::from(resource[4]) | u64::from(resource[5]) << 32;
                let words: &[u32; 10] = desc[..10].try_into().unwrap_or(&[0; 10]);
                let fed = crate::heapfeed::holds(base, width);
                if *unordered {
                    let host_desc = uav_desc(words);
                    let range = if capture_buffer || !fed {
                        // SAFETY: a buffer view's union member.
                        let b = unsafe { host_desc.Anonymous.Buffer };
                        let elem = if b.StructureByteStride > 0 {
                            Some(u64::from(b.StructureByteStride))
                        } else if b.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0 {
                            Some(4)
                        } else {
                            crate::resource::element(host_desc.Format.0 as u32).map(|(e, _)| e)
                        };
                        elem.map(|e| (base + b.FirstElement * e, u64::from(b.NumElements) * e))
                    } else {
                        None
                    };
                    let (addr, len) = match extent {
                        Some(ext) => ext,
                        None if fed => (base, width),
                        None => {
                            let read_end = range.map_or(base.saturating_add(width), |(at, l)| at.saturating_add(l));
                            (base, crate::shadow::view_extent(base, width, read_end))
                        }
                    };
                    return buffer_srv_or_uav(true, addr, len, range, None, Some(host_desc), words);
                } else {
                    let host_desc = srv_desc(words);
                    let range = if capture_buffer || !fed {
                        let elem = element_size(&host_desc);
                        // SAFETY: a buffer view's union member.
                        let b = unsafe { host_desc.Anonymous.Buffer };
                        Some((base + b.FirstElement * elem, u64::from(b.NumElements) * elem))
                    } else {
                        None
                    };
                    let (addr, len) = match extent {
                        Some(ext) => ext,
                        None if fed => (base, width),
                        None => {
                            let read_end = range.map_or(base.saturating_add(width), |(at, l)| at.saturating_add(l));
                            (base, crate::shadow::view_extent(base, width, read_end))
                        }
                    };
                    return buffer_srv_or_uav(false, addr, len, range, Some(host_desc), None, words);
                }
            }
            if crate::texevents::takes(view) {
                return (make_event(view, at).map(|(kept, _)| (kept, 0)), None);
            }
            // (Pinned until its view is made: not only a draw that reads the
            // slot, which keeps the title from releasing it, comes here.)
            if let Some((view, _pin)) = placed_texture_with(view, true) {
                let made = make(&view, at);
                #[cfg(feature = "diagnostics")]
                if made.is_none()
                    && let View::Shader(r, _) = view
                {
                    crate::nullviews::made(if crate::resource::host_resource(r as crate::object::This).is_none() {
                        crate::nullviews::OLD_NO_HOST
                    } else {
                        crate::nullviews::OLD_REFUSED
                    });
                }
                return (made, None);
            }
            #[cfg(feature = "diagnostics")]
            if !*unordered && resource[0] != BUFFER {
                crate::nullviews::made(crate::nullviews::OLD_NO_RESOURCE);
            }
            if resource[0] != BUFFER {
                // shortcut: unordered access to a texture the title placed
                // itself is not mirrored; give it a resource as shader
                // views of such textures get when a dispatch writes one.
                once!(dimension = resource[0], "unordered texture view: of a texture the title placed, not mirrored, not made");
                return (None, None);
            }
            // The resource description's width, after the alignment, cut
            // to the buffer it pads ([`buffer_extent`]).
            let range = if capture_buffer || extent.is_none() {
                buffer_range(view)
            } else {
                None
            };
            let Some((address, len)) = extent.or_else(|| buffer_extent_with_range(view, range)) else {
                return (None, None);
            };
            let words: &[u32; 10] = desc[..10].try_into().unwrap_or(&[0; 10]);
            buffer_srv_or_uav(*unordered, address, len, range, None, None, words)
        }
    }
}

/// The host view of a placed texture of `crate::texevents`: of its entry's
/// texture, with the view's levels moved to those it holds; with the entry's
/// texture. `None` (a null view): no entry of the view's description at its
/// address, or a view the host refuses.
fn make_event(
    view: &View,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) -> Option<(Kept, std::sync::Arc<crate::texevents::Hosted>)> {
    make_event_found(at, crate::texevents::lookup(view), false)
}

/// [`make_event`] of what the registry had for the view when it was read
/// (`crate::texevents` `lookup`; a title slot's making, `judged`: what
/// `crate::texevents::hold` judged).
fn make_event_found(
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    found: Result<(std::sync::Arc<crate::texevents::Hosted>, [u32; 10]), crate::texevents::Miss>,
    judged: bool,
) -> Option<(Kept, std::sync::Arc<crate::texevents::Hosted>)> {
    let (hosted, words) = match found {
        Ok(found) => found,
        Err(_miss) => {
            #[cfg(feature = "diagnostics")]
            crate::nullviews::made(match _miss {
                crate::texevents::Miss::NoEntry => crate::nullviews::NO_ENTRY,
                crate::texevents::Miss::Other => crate::nullviews::OTHER_DESC,
                crate::texevents::Miss::NoMemory => crate::nullviews::NO_MEMORY,
                crate::texevents::Miss::Creation => crate::nullviews::CREATION,
            });
            return None;
        }
    };
    // (Made here if neither the texture thread nor a drain needed it yet;
    // none: the host had no memory for it.)
    let Some(texture) = hosted.texture(crate::texevents::Maker::Slot) else {
        #[cfg(feature = "diagnostics")]
        crate::nullviews::made(crate::nullviews::REFUSED);
        return None;
    };
    let kept = make_event_texture(at, &hosted, texture, &words, judged)?;
    Some((kept, hosted))
}

/// Makes the host SRV at `at` for an already-created registry texture `texture`.
/// Separated from [`make_event_found`] so the off-lock `By::Ahead` path can run
/// `GetDesc` and `CreateShaderResourceView` with neither `SHADER_HEAPS` nor
/// `made_locks` held.
fn make_event_texture(
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    hosted: &crate::texevents::Hosted,
    texture: &ID3D12Resource,
    words: &[u32; 10],
    judged: bool,
) -> Option<Kept> {
    let host = host()?;
    let mut desc = srv_desc(words);
    if !event_view_fits(texture, &mut desc) {
        #[cfg(feature = "diagnostics")]
        crate::nullviews::made(crate::nullviews::REFUSED);
        return None;
    }
    #[cfg(feature = "diagnostics")]
    crate::nullviews::made(if hosted.ready() { 0 } else { crate::nullviews::NOT_FILLED });
    // SAFETY: a live texture and a slot of our heap.
    unsafe { host.device.CreateShaderResourceView(texture, Some(&desc), at) };
    // The view's age at this write (`crate::texevents::view_age`): a view
    // first made here is noted now. A title slot's is counted by its age
    // (lists already on the card read the slot); a view first made in a
    // list's own slot is counted apart (only lists recorded after this
    // read that slot, `super::stage`).
    if crate::texevents::view_age_watched() {
        use std::sync::atomic::Ordering::Relaxed;
        let (started, finished) = (crate::host::started(), crate::host::finished());
        // (A view made after a note that none would be, which the same
        // checks above rule out, is noted as made now and counted young.)
        let stamp = match hosted.view_note(words) {
            Some(crate::texevents::ViewNote::Made(stamp)) => Some(stamp),
            Some(crate::texevents::ViewNote::NoView) | None => None,
        };
        if stamp.is_none() {
            hosted.view_noted(words, crate::texevents::ViewNote::Made(started));
        }
        if judged {
            let age = if finished >= started {
                2
            } else if stamp.is_some_and(|s| finished >= s) {
                0
            } else {
                1
            };
            crate::texevents::VIEW_AGES[age].fetch_add(1, Relaxed);
        } else if stamp.is_none() {
            crate::texevents::VIEWS_BY_LISTS.fetch_add(1, Relaxed);
        }
    }
    crate::shows::wrote(at, Some(texture), "as a view of a placed texture");
    Some(Some(texture.clone()))
}

/// Whether the host can make the shader view `desc` of a registry texture
/// ([`fits`], which may change its format, then [`in_texture`]): both judged
/// from one description of `texture`, asked of the runtime once.
fn event_view_fits(texture: &ID3D12Resource, desc: &mut D3D12_SHADER_RESOURCE_VIEW_DESC) -> bool {
    // SAFETY: a live resource.
    let d = unsafe { texture.GetDesc() };
    fits_desc(&d, Some(&mut desc.Format), false, &[]) && in_texture_desc(&d, &view_words(desc), 4, false)
}

/// The host view a slot's record of `hosted` with the view `words` is made
/// of ([`make_event_found`]), made now in a slot of a heap no list reads,
/// if it was not made yet (`crate::texevents::view_age`): the host keeps a
/// texture's views by description, so the slot's write later finds this
/// one. Noted with the number of the last submission started; words that
/// slot's write makes no view of (the same checks) are noted so
/// (`crate::texevents::ViewNote::NoView`), and checked again at every
/// call: a view made of them after all is noted as made then. Left without
/// a note only if the view could not be made here: a title slot then waits
/// and this is tried again (`crate::texevents::hold`). `by`: who asks, if
/// the texture is made now.
pub(crate) fn preview(hosted: &crate::texevents::Hosted, words: &[u32; 10], by: crate::texevents::Maker) {
    struct Scratch(ID3D12DescriptorHeap);
    // SAFETY: D3D12 heaps are free-threaded; the slot is written under the lock.
    unsafe impl Send for Scratch {}
    static SCRATCH: std::sync::Mutex<Option<Scratch>> = std::sync::Mutex::new(None);
    use crate::texevents::ViewNote;
    if matches!(hosted.view_note(words), Some(ViewNote::Made(_))) {
        return;
    }
    let Some(host) = host() else { return };
    let Some(texture) = hosted.texture(by) else {
        hosted.view_noted(words, ViewNote::NoView);
        return;
    };
    let mut desc = srv_desc(words);
    if !event_view_fits(texture, &mut desc) {
        hosted.view_noted(words, ViewNote::NoView);
        return;
    }
    let mut scratch = SCRATCH.lock().unwrap_or_else(|e| e.into_inner());
    if matches!(hosted.view_note(words), Some(ViewNote::Made(_))) {
        return;
    }
    if scratch.is_none() {
        // SAFETY: a plain heap of one view, not shader visible.
        let heap: windows::core::Result<ID3D12DescriptorHeap> = unsafe {
            host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 1,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                NodeMask: 0,
            })
        };
        let Ok(heap) = heap else { return };
        *scratch = Some(Scratch(heap));
    }
    let Some(Scratch(heap)) = scratch.as_ref() else { return };
    // SAFETY: a live texture and the scratch heap's one slot, under its lock.
    unsafe {
        host.device.CreateShaderResourceView(texture, Some(&desc), heap.GetCPUDescriptorHandleForHeapStart());
    }
    hosted.view_noted(words, ViewNote::Made(crate::host::started()));
    PREVIEWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Views made ahead by [`preview`].
pub(crate) static PREVIEWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A shader view of a texture the title placed in memory itself, as a view
/// of the resource made for that memory (on first use); one in another
/// format, of the memory of a texture the host writes, that the pair table
/// casts (`crate::formatviews`), as a view of that texture.
pub(crate) fn placed_texture(view: &View) -> Option<View> {
    placed_texture_with(view, false).map(|(view, _)| view)
}

/// [`placed_texture`], with what keeps the title's texture alive that a cast
/// view is of (the textures made for placed views live for the run). `making`:
/// for the making of a slot, counted.
fn placed_texture_with(view: &View, making: bool) -> Option<(View, Option<crate::resource::Pinned>)> {
    const BUFFER: u32 = 1;
    use crate::formatviews::{N, add};
    let View::Placed(false, resource, desc) = view else {
        return None;
    };
    // The registry's views lie where no texture the host writes does
    // (`crate::texevents::takes`): none of them is a cast view.
    if resource[0] == BUFFER || crate::texevents::takes(view) {
        return None;
    }
    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
    let words: Option<[u32; 10]> = desc[..10].try_into().ok();
    // The view's format, or the description's if it names none.
    let format = if desc[0] != 0 { desc[0] } else { resource[8] };
    match crate::resource::cast_at(address, resource, format) {
        Some(Ok((written, copy))) => {
            if making {
                add(N::Views, 1);
                copy.note_cast_view();
            }
            return Some((View::Shader(written.get() as usize, words), Some(written)));
        }
        Some(Err(why)) if making => add(
            match why {
                crate::resource::Left::Shape => N::LeftShape,
                crate::resource::Left::NotCastable => N::LeftNotCastable,
            },
            1,
        ),
        _ => {}
    }
    let texture = crate::resource::texture_at(address, resource)?;
    Some((View::Shader(texture as usize, words), None))
}

/// What a use of a texture view finds the view to be (`crate::draw`'s
/// `readable`): the view a placed one stands for, and that view's texture on
/// the host. A staged view of a texture keeps it from its making
/// (`super::stage`'s `Kept`), and a use of it does only what belongs to the
/// list. It is a property of the view while the staged view answers:
/// - a placed view's answer, a cast, an alias and whether the title's
///   events take the view are found by what lies at the view's address (a
///   texture the host writes, a texture object), and each change there is
///   told (`crate::resource`'s `object_changed`), which makes the staged
///   views of that address again (`super::stage::changed`);
/// - a host copy is made once, with its twin, before the staged view's own
///   host view is made of it, and is kept until the title releases the
///   texture, which ends the views of it (`super::stage::forgot`; the
///   textures made for placed views are kept for the run).
pub(crate) struct TextureUse {
    /// A view the title placed, as a view of the texture made for its
    /// memory or cast over it ([`placed_texture`]); none for any other view.
    pub(crate) placed: Option<View>,
    /// The host side of the view (as placed).
    pub(crate) side: TextureSide,
}

/// A texture view's host side, as a use asks for it ([`TextureUse`]).
#[derive(Default)]
pub(crate) struct TextureSide {
    /// A view the title placed in another format that is a view of the
    /// texture the host writes there (`crate::formatviews`).
    pub(crate) cast: bool,
    /// The texture's host copy.
    pub(crate) copy: Option<std::sync::Arc<crate::resource::HostTexture>>,
    /// Of an unordered view of a depth texture: its colour twin, which the
    /// writes go to (`crate::resource::Twin`).
    pub(crate) twin: Option<std::sync::Arc<crate::resource::Twin>>,
    /// Of a shader view of a texture made for a placed view: the texture the
    /// host writes in the same memory, whose texels it shows
    /// (`crate::resource::alias_of`). Which it is, not to be read by: a use
    /// asks for it again, pinned.
    pub(crate) alias: Option<usize>,
}

impl TextureSide {
    /// Of `view`, a view as [`placed_texture`] leaves it (`placed`: one it
    /// gave), found as a use finds it: the host copy is made if it is not
    /// yet. Empty for a view of neither kind.
    pub(crate) fn of(view: &View, placed: bool) -> Self {
        match view {
            View::Shader(resource, _) => {
                let this = *resource as crate::object::This;
                TextureSide {
                    cast: placed && !crate::resource::made_for_views(this),
                    copy: crate::resource::host_side(this).map(|(copy, _)| copy),
                    twin: None,
                    alias: crate::resource::alias_of(this).map(|source| source.get() as usize),
                }
            }
            View::Unordered(resource, ..) => {
                let this = *resource as crate::object::This;
                match crate::resource::host_side(this) {
                    Some((copy, mut twin)) => {
                        if twin.is_none() && crate::perf_flags::lazy_depth_twins() {
                            twin = crate::resource::ensure_twin(this);
                        }
                        TextureSide { copy: Some(copy), twin, ..TextureSide::default() }
                    }
                    None => TextureSide::default(),
                }
            }
            _ => TextureSide::default(),
        }
    }

    /// Whether `other` is the same host side.
    pub(crate) fn same(&self, other: &TextureSide) -> bool {
        fn same<T>(a: &Option<std::sync::Arc<T>>, b: &Option<std::sync::Arc<T>>) -> bool {
            match (a, b) {
                (Some(a), Some(b)) => std::sync::Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
        }
        self.cast == other.cast
            && same(&self.copy, &other.copy)
            && same(&self.twin, &other.twin)
            && self.alias == other.alias
    }
}

/// What a use of `view` finds it to be ([`TextureUse`]), asked as a use asks,
/// if it is a view of a texture: a shader or unordered view of one, or a
/// view the title placed in a texture's memory. None for a view of a buffer
/// and of nothing.
pub(crate) fn texture_use(view: &View) -> Option<TextureUse> {
    const BUFFER: u32 = 1;
    let (placed, _pin) = placed_texture_with(view, false).unzip();
    let shown = placed.as_ref().unwrap_or(view);
    let texture = match shown {
        View::Shader(r, _) | View::Unordered(r, ..) => {
            *r != 0 && crate::resource::buffer_bytes(*r as crate::object::This).is_none()
        }
        View::Placed(false, resource, _) => resource[0] != BUFFER,
        _ => false,
    };
    if !texture {
        return None;
    }
    let side = TextureSide::of(shown, placed.is_some());
    Some(TextureUse { placed, side })
}

/// Diagnostics builds: at every use of a
/// staged view's kept [`TextureUse`], it is compared with the one a use
/// finds now ([`texture_use`]); differences counted (`drawstat`), the first
/// few said. What a use finds now is asked as a use asks: the host copy of
/// a texture the kept one does not name is made if it is not yet, as the
/// use would have made it without the kept one.
#[cfg(feature = "diagnostics")]
pub(crate) mod texture_check {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use super::{TextureUse, View, drawstat};

    /// `kept`, a staged view's of `view`, against what a use finds now.
    pub(crate) fn compare(view: &View, kept: &TextureUse) {
        drawstat::add(drawstat::TEXTURE_CHECK_COMPARED, 1);
        let fresh = super::texture_use(view);
        if fresh.as_ref().is_some_and(|f| f.placed == kept.placed && f.side.same(&kept.side)) {
            return;
        }
        drawstat::add(drawstat::TEXTURE_CHECK_DIFFERENT, 1);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 16 {
            let describe = |t: Option<&TextureUse>| match t {
                Some(t) => format!(
                    "placed {:?}, cast {}, copy {:?}, twin {}, alias {:x?}",
                    t.placed,
                    t.side.cast,
                    t.side.copy.as_ref().map(std::sync::Arc::as_ptr),
                    t.side.twin.is_some(),
                    t.side.alias,
                ),
                None => "no texture".into(),
            };
            tracing::warn!(
                ?view,
                "bind path check: a staged view kept another texture than a use finds now: kept {}, found {} \
                 (the first 16 are said)",
                describe(Some(kept)),
                describe(fresh.as_ref()),
            );
        }
    }
}

/// `XIAOHU_NULL_PLACED_ZERO` / `VICTORY_NULL_PLACED_ZERO` (opt-in, default OFF;
/// `=1` enables): leaves placed texture SRVs with GPU address `0` as true D3D12
/// null views (`(0, 0, 0, 0)`) instead of substituting the opaque 0.5-grey
/// stand-in, while keeping the grey stand-in for non-zero late-loading textures.
fn null_placed_zero_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("XIAOHU_NULL_PLACED_ZERO")
            .or_else(|_| std::env::var("VICTORY_NULL_PLACED_ZERO"))
            .is_ok_and(|v| matches!(v.trim(), "1" | "true" | "on" | "yes" | "TRUE" | "ON" | "YES"));
        if on {
            tracing::info!(
                "textures: placed SRVs with address 0 left as true null views instead of 0.5-grey stand-ins \
                 (XIAOHU_NULL_PLACED_ZERO=1)"
            );
        }
        on
    })
}

/// Whether `try_neutral_placed` should be skipped for placed SRV `addr` when
/// `null_placed_zero` is active.
fn skip_neutral_for_addr(addr: u64, null_placed_zero: bool) -> bool {
    null_placed_zero && addr == 0
}

/// Classifies a title slot's encoded `last_real_frame` word (`0` = never shown;
/// bit 31 = freed since last real; bits 0..31 = frame) against `current_frame`.
fn classify_last_real_word(word: u32, current_frame: u64) -> crate::texevents::StandinSlot {
    if word == 0 {
        return crate::texevents::StandinSlot::FirstTime;
    }
    let freed = (word & 0x8000_0000) != 0;
    let last_frame = u64::from(word & 0x7FFF_FFFF);
    if current_frame.saturating_sub(last_frame) <= 300 {
        if freed {
            crate::texevents::StandinSlot::FreedReuse
        } else {
            crate::texevents::StandinSlot::ReshownReal
        }
    } else {
        crate::texevents::StandinSlot::FirstTime
    }
}

/// A null view of the kind `view` is, for a slot whose view the host
/// cannot make: unordered access (to a buffer or a 2D texture) or a shader
/// view. Writes to it are dropped, reads give zeros.
pub(super) fn null_for(view: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    null_for_with_slot(view, at, None);
}

fn null_for_with_slot(
    view: &View,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    slot_state: Option<crate::texevents::StandinSlot>,
) {
    write_null(view, at, slot_state, true, |r| {
        crate::resource::buffer_bytes(*r as crate::object::This).is_some()
    });
}

/// The title object may already have been freed when its staging slot retires.
/// Consult the host resource still owned by the slot if its view needs the
/// dimension. Writes a true null view (never a neutral stand-in) because the
/// slot is returning to the free list.
pub(super) fn null_for_retired(
    view: &View,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    resource: Option<&ID3D12Resource>,
) {
    write_null(view, at, None, false, |r| match resource {
        // SAFETY: the staging slot retains this host reference through the descriptor write.
        Some(res) => unsafe { res.GetDesc().Dimension == D3D12_RESOURCE_DIMENSION_BUFFER },
        None => crate::resource::buffer_bytes(*r as crate::object::This).is_some(),
    });
}

fn write_null(
    view: &View,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    slot_state: Option<crate::texevents::StandinSlot>,
    use_neutral: bool,
    is_buffer: impl Fn(&usize) -> bool,
) {
    let Some(host) = host() else { return };
    // Unordered views: whether a buffer, and the title's view dimension.
    let (buffer, dimension): (bool, Option<u32>) = match view {
        View::Unordered(r, _, desc) => (
            is_buffer(r) || desc.is_some_and(|d| d[1] == 1),
            desc.map(|d| d[1]),
        ),
        View::Placed(true, resource, desc) => (resource[0] == 1, Some(desc[1])),
        // Shader views of buffers read nothing through a null buffer view:
        // a null 2D view where the shader expects a buffer is a mismatch
        // the hardware does not survive in general (GPU-based validation
        // reports it).
        View::Shader(r, desc) if is_buffer(r) || desc.is_some_and(|d| d[1] == 1) => {
            return null_buffer_view(&host.device, at);
        }
        View::Placed(false, resource, _) if resource[0] == 1 => return null_buffer_view(&host.device, at),
        // Textures: a null view of the title's dimension (1D, arrays, 3D,
        // cubes), not always 2D. For waiting/unloaded placed texture SRVs of
        // floating/normalized colour formats, bind a 1x1 neutral (0.5, 0.5,
        // 0.5, 1.0) stand-in instead of sampling pitch-black zeros.
        View::Shader(_, Some(desc)) => return null_like(desc, at),
        View::Placed(false, resource, desc) => {
            let words: &[u32; 10] = desc[..10].try_into().unwrap_or(&[0; 10]);
            if use_neutral {
                let addr = u64::from(desc[10]) | (u64::from(desc[11]) << 32);
                if !skip_neutral_for_addr(addr, null_placed_zero_on()) && try_neutral_placed(resource, words, at) {
                    crate::texevents::record_neutral_standin(
                        resource,
                        addr,
                        slot_state.unwrap_or(crate::texevents::StandinSlot::Staged),
                    );
                    return;
                }
            }
            return null_like(words, at);
        }
        View::Constant(..) => {
            let desc = D3D12_CONSTANT_BUFFER_VIEW_DESC::default();
            // SAFETY: a slot of our heap; a zero location makes a null view.
            unsafe { host.device.CreateConstantBufferView(Some(&desc), at) };
            return crate::shows::wrote(at, None, "null");
        }
        _ => return null_view(at),
    };
    let desc = if buffer {
        null_uav_buffer_desc(view)
    } else {
        null_uav_desc(dimension, unordered_format(view))
    };
    // SAFETY: a slot of our heap; a null resource is allowed with a desc.
    unsafe {
        host.device.CreateUnorderedAccessView(
            None::<&ID3D12Resource>,
            None::<&ID3D12Resource>,
            Some(&desc),
            at,
        )
    };
    crate::shows::wrote(at, None, "null");
}

/// How a shader takes the channels of a view's format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Channels {
    /// Float and normalized formats (`FLOAT`, `UNORM`, `SNORM`, sRGB).
    Float,
    /// `UINT`.
    Unsigned,
    /// `SINT`.
    Signed,
}

/// The channel class of a view in the title's `format`. Depth formats are
/// read as their colour formats and a typeless format as floats (as
/// `twin_uav` and `typeless_as_float` show them); a stencil plane is
/// unsigned. `None` for no format, and for block-compressed, video and
/// other formats no unordered or buffer view has.
fn channels(format: u32) -> Option<Channels> {
    Some(match crate::resource::pc_format(format) {
        // UINT, then SINT, with the stencil planes.
        3 | 7 | 12 | 17 | 22 | 25 | 30 | 36 | 42 | 47 | 50 | 57 | 62 => Channels::Unsigned,
        4 | 8 | 14 | 18 | 32 | 38 | 43 | 52 | 59 | 64 => Channels::Signed,
        // The rest of R32G32B32A32 to A8, R9G9B9E5, B5G6R5 to B8G8R8X8,
        // B4G4R4A4 and the console's 10-bit float colours.
        1..=65 | 67 | 85..=93 | 115..=117 => Channels::Float,
        _ => return None,
    })
}

/// The format the title names for unordered view `view`: its description's,
/// or the resource description's for a placed view that names none. `None`
/// where it names none.
fn unordered_format(view: &View) -> Option<u32> {
    let format = match view {
        View::Unordered(_, _, Some(desc)) => desc[0],
        View::Placed(true, resource, desc) if desc[0] == 0 => resource[8],
        View::Placed(true, _, desc) => desc[0],
        _ => 0,
    };
    (format != 0).then_some(format)
}

/// The format of the null typed unordered view (of a buffer or a texture)
/// standing for a view in the title's `format`: of float channels where
/// that format's are float or normalized, R32_UINT for every other and for
/// none. A shader's handle names its channels' class and the view under it
/// must be of that class, a null one too: GPU-based validation reports an
/// R32_UINT null under a float handle ("UAV resource format channel class
/// differs ... Component Type Expected: FLOAT/UNORM/SNORM, Component Type
/// In Descriptor: UINT"). Translated shaders read and write float and
/// normalized views through float handles; their integer handles (atomics,
/// halves) are unsigned, so a signed view's null stays unsigned. Never the
/// title's own format: the host refuses a null view in most of them
/// (typeless, depth, sRGB, formats it cannot store) and removes the device.
fn null_uav_format(format: Option<u32>) -> DXGI_FORMAT {
    match format.and_then(channels) {
        Some(Channels::Float) => DXGI_FORMAT_R32_FLOAT,
        _ => DXGI_FORMAT_R32_UINT,
    }
}

/// Whether the null unordered buffer view standing for `view` is raw: it is
/// unless `view` is typed (a format, no stride, not raw). Raw and
/// structured views are made raw on the host (`buffer_uav`) and translated
/// shaders read untyped buffers through raw handles. A view with no
/// description is taken as raw, as most buffer reads are.
fn null_uav_buffer_raw(view: &View) -> bool {
    const BUFFER: u32 = 1;
    let words: &[u32; 10] = match view {
        View::Unordered(_, _, Some(d)) if d[1] == BUFFER => d,
        View::Placed(true, resource, d) if resource[0] == BUFFER => match d[..10].try_into() {
            Ok(w) => w,
            Err(_) => return true,
        },
        _ => return true,
    };
    let d = uav_desc(words);
    // SAFETY: buffer view's union member.
    let b = unsafe { d.Anonymous.Buffer };
    let raw = b.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0;
    raw || b.StructureByteStride != 0 || d.Format == DXGI_FORMAT_UNKNOWN
}

/// The null unordered buffer view standing for `view`, of the kind its own
/// view would be ([`null_uav_buffer_raw`]): GPU-based validation reports a
/// typed null under a raw handle ("UAV Dimension Expected: RawBuffer,
/// UAV Dimension In Descriptor: TypedBuffer"). A typed one has the channel
/// class of the view's format ([`null_uav_format`]).
fn null_uav_buffer_desc(view: &View) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    if null_uav_buffer_raw(view) {
        D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    NumElements: 1,
                    Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                    ..Default::default()
                },
            },
        }
    } else {
        D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: null_uav_format(unordered_format(view)),
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            ..Default::default()
        }
    }
}

/// A null texture UAV of the title's view dimension (1D, 1D or 2D arrays,
/// 3D), 2D if it names none: a 2D null view where the shader writes a 3D
/// texture is a mismatch GPU-based validation reports (the world's wind
/// field, CS_CopyWindFieldBeforeUpdateWithSmooth). Its channels are of the
/// class of the title's view `format` ([`null_uav_format`]), unsigned if it
/// names none.
fn null_uav_desc(dimension: Option<u32>, format: Option<u32>) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    let mut desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: null_uav_format(format),
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        ..Default::default()
    };
    match dimension.map(|d| D3D12_UAV_DIMENSION(d as i32)) {
        Some(D3D12_UAV_DIMENSION_TEXTURE1D) => {
            desc.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE1D;
        }
        Some(D3D12_UAV_DIMENSION_TEXTURE1DARRAY) => {
            desc.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE1DARRAY;
            desc.Anonymous.Texture1DArray = D3D12_TEX1D_ARRAY_UAV {
                ArraySize: 1,
                ..Default::default()
            };
        }
        Some(D3D12_UAV_DIMENSION_TEXTURE2DARRAY) => {
            desc.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2DARRAY;
            desc.Anonymous.Texture2DArray = D3D12_TEX2D_ARRAY_UAV {
                ArraySize: 1,
                ..Default::default()
            };
        }
        Some(D3D12_UAV_DIMENSION_TEXTURE3D) => {
            desc.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE3D;
            desc.Anonymous.Texture3D = D3D12_TEX3D_UAV {
                WSize: u32::MAX,
                ..Default::default()
            };
        }
        _ => {}
    }
    desc
}

/// A buffer view that reads zeros (raw, as translated shaders mostly read
/// buffers).
pub(crate) fn null_buffer_view(device: &ID3D12Device, at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let desc = null_buffer_view_desc();
    // SAFETY: a slot of our heap; a null resource is allowed with a desc.
    unsafe { device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), at) };
    crate::shows::wrote(at, None, "null");
}

/// [`null_buffer_view`]'s description.
fn null_buffer_view_desc() -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV {
                NumElements: 1,
                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                ..Default::default()
            },
        },
    }
}

/// Persistent 1x1 neutral `(0.5, 0.5, 0.5, 1.0)` stand-in texture kinds for
/// waiting/unloaded placed texture SRVs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Neutral {
    /// 1x1 2D texture, for 2D and 2D array views.
    Flat = 0,
    /// 1-texel 1D texture, for 1D and 1D array views.
    Line = 1,
    /// 1x1x1 3D texture, for 3D volume views.
    Volume = 2,
    /// 1x1 6-slice 2D texture, for cube and cube array views.
    Cube = 3,
}

/// Process-lifetime neutral stand-in resource wrapper (`ID3D12Resource` is
/// free-threaded for read-only SRV binding).
struct NeutralTexture(ID3D12Resource);
// SAFETY: D3D12 resources are free-threaded; these are immutable after upload.
unsafe impl Send for NeutralTexture {}
// SAFETY: as above.
unsafe impl Sync for NeutralTexture {}

/// Whether DXGI format `fmt` (after `pc_format`) is a floating-point or
/// normalized colour format compatible with a float4 `R8G8B8A8_UNORM` neutral
/// stand-in. Integer (`_UINT`/`_SINT`), depth/stencil, typeless, and planar
/// formats return `false` so they keep a null (`None`) view.
fn neutral_format_ok(fmt: u32) -> bool {
    matches!(
        fmt,
        // R32G32B32A32_FLOAT, R32G32B32_FLOAT
        2 | 6
        // R16G16B16A16_FLOAT, UNORM, SNORM
        | 10 | 11 | 13
        // R32G32_FLOAT
        | 16
        // R10G10B10A2_UNORM, R11G11B10_FLOAT
        | 24 | 26
        // R8G8B8A8_UNORM, UNORM_SRGB, SNORM
        | 28 | 29 | 31
        // R16G16_FLOAT, UNORM, SNORM
        | 34 | 35 | 37
        // R32_FLOAT
        | 41
        // R8G8_UNORM, SNORM
        | 49 | 51
        // R16_FLOAT, UNORM, SNORM
        | 54 | 56 | 58
        // R8_UNORM, SNORM
        | 61 | 63
        // R1_UNORM, R9G9B9E5_SHAREDEXP
        | 66 | 67
        // BC1, BC2, BC3 (UNORM & UNORM_SRGB)
        | 71 | 72 | 74 | 75 | 77 | 78
        // BC4, BC5 (UNORM & SNORM)
        | 80 | 81 | 83 | 84
        // B5G6R5, B5G5R5A1, B8G8R8A8_UNORM, B8G8R8X8_UNORM
        | 85 | 86 | 87 | 88
        // R10G10B10_XR_BIAS_A2_UNORM, B8G8R8A8_UNORM_SRGB, B8G8R8X8_UNORM_SRGB
        | 89 | 91 | 93
        // BC6H (UF16, SF16), BC7 (UNORM & UNORM_SRGB)
        | 95 | 96 | 98 | 99
        // B4G4R4A4_UNORM
        | 115
    )
}

const ALL_NEUTRALS: [Neutral; 4] = [Neutral::Flat, Neutral::Line, Neutral::Volume, Neutral::Cube];

static NEUTRALS: std::sync::OnceLock<[Option<NeutralTexture>; 4]> = std::sync::OnceLock::new();

/// Pre-creates and uploads all 4 tiny 1x1 neutral `(0.5, 0.5, 0.5, 1.0)`
/// `R8G8B8A8_UNORM` stand-in textures (`Flat`, `Line`, `Volume`, `Cube`) on a
/// single shared one-shot copy command list once at startup, preventing
/// mid-frame stalls from per-kind copy-queue creation and synchronous fence
/// waits.
pub(crate) fn prewarm_neutral_stand_ins(device: &ID3D12Device) {
    let _ = NEUTRALS.get_or_init(|| make_all_neutrals(device));
}

/// Returns the persistent 1x1 neutral `(0.5, 0.5, 0.5, 1.0)` `R8G8B8A8_UNORM`
/// stand-in texture of `kind`.
fn neutral_of(kind: Neutral) -> Option<&'static ID3D12Resource> {
    NEUTRALS
        .get_or_init(|| {
            let Some(host) = host() else {
                return [const { None }; 4];
            };
            make_all_neutrals(&host.device)
        })[kind as usize]
        .as_ref()
        .map(|t| &t.0)
}

/// Creates all 4 1x1 `R8G8B8A8_UNORM` neutral stand-in textures filled with
/// `[0x80, 0x80, 0x80, 0xFF]` (`(0.5, 0.5, 0.5, 1.0)`) using a single shared
/// copy queue, command list, 256-byte upload buffer, and fence completion wait,
/// leaving all textures in `D3D12_RESOURCE_STATE_COMMON` so read-only SRV
/// promotion works anywhere.
fn make_all_neutrals(device: &ID3D12Device) -> [Option<NeutralTexture>; 4] {
    make_all_neutrals_inner(device).unwrap_or([const { None }; 4])
}

fn make_all_neutrals_inner(device: &ID3D12Device) -> Option<[Option<NeutralTexture>; 4]> {
    use windows::core::Interface;

    // SAFETY: plain D3D12 resource creation, mapping, single-batch copy, and
    // fence completion wait before temporary upload/queue/list objects drop.
    unsafe {
        let mut upload: Option<ID3D12Resource> = None;
        device
            .CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_UPLOAD,
                    ..Default::default()
                },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: 256,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: DXGI_FORMAT_UNKNOWN,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_GENERIC_READ,
                None,
                &mut upload,
            )
            .ok()?;
        let upload = upload?;
        let mut mapped: *mut std::ffi::c_void = std::ptr::null_mut();
        upload.Map(0, None, Some(&mut mapped)).ok()?;
        let pixels = std::slice::from_raw_parts_mut(mapped.cast::<[u8; 4]>(), 64);
        pixels.fill([0x80, 0x80, 0x80, 0xFF]);
        upload.Unmap(0, None);

        let queue: ID3D12CommandQueue = device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_COPY,
                ..Default::default()
            })
            .ok()?;
        let allocator: ID3D12CommandAllocator =
            device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY).ok()?;
        let list: ID3D12GraphicsCommandList = device
            .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)
            .ok()?;
        let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                Width: 1,
                Height: 1,
                Depth: 1,
                RowPitch: 256,
            },
        };
        let source = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&upload),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: footprint,
            },
        };

        let mut created: [Option<NeutralTexture>; 4] = [const { None }; 4];
        for kind in ALL_NEUTRALS {
            let (dimension, depth_or_array) = match kind {
                Neutral::Flat => (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 1u16),
                Neutral::Line => (D3D12_RESOURCE_DIMENSION_TEXTURE1D, 1),
                Neutral::Volume => (D3D12_RESOURCE_DIMENSION_TEXTURE3D, 1),
                Neutral::Cube => (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 6),
            };
            let mut made: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_DEFAULT,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: dimension,
                        Width: 1,
                        Height: 1,
                        DepthOrArraySize: depth_or_array,
                        MipLevels: 1,
                        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut made,
                )
                .ok()?;
            let made = made?;
            crate::host::name(&made, || format!("neutral stand-in {kind:?}"));
            let subresources = if dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
                1
            } else {
                u32::from(depth_or_array)
            };
            for sub in 0..subresources {
                let to = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&made),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: sub,
                    },
                };
                list.CopyTextureRegion(&to, 0, 0, 0, &source, None);
            }
            created[kind as usize] = Some(NeutralTexture(made));
        }

        list.Close().ok()?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
        let cmd: ID3D12CommandList = list.cast().ok()?;
        queue.ExecuteCommandLists(&[Some(cmd)]);
        queue.Signal(&fence, 1).ok()?;
        if fence.GetCompletedValue() < 1 {
            fence
                .SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default())
                .ok()?;
        }
        tracing::info!("textures: neutral 0.5-grey stand-ins prewarmed for Flat/Line/Volume/Cube placed SRVs");
        Some(created)
    }
}

/// Writes a neutral `(0.5, 0.5, 0.5, 1.0)` stand-in SRV at `at` for a waiting
/// or unloaded placed texture view when its format is a floating/normalized
/// colour format and its dimension is 1D, 1DArray, 2D, 2DArray, 3D, Cube, or
/// CubeArray. Returns `false` for integer/depth/MS/unknown views so the caller
/// writes a true null (`None`) descriptor.
fn try_neutral_placed(
    resource: &[u32; 14],
    words: &[u32; 10],
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) -> bool {
    const BUFFER: u32 = 1;
    const TEXTURE1D: u32 = 2;
    const TEXTURE1D_ARRAY: u32 = 3;
    const TEXTURE2D: u32 = 4;
    const TEXTURE2D_ARRAY: u32 = 5;
    const TEXTURE3D: u32 = 8;
    const TEXTURECUBE: u32 = 9;
    const TEXTURECUBE_ARRAY: u32 = 10;

    if resource[0] == BUFFER {
        return false;
    }
    let raw_fmt = if words[0] != 0 { words[0] } else { resource[8] };
    if !neutral_format_ok(crate::resource::pc_format(raw_fmt)) {
        return false;
    }
    let srv = |dimension, anonymous| D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        ViewDimension: dimension,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: anonymous,
    };
    let (kind, desc) = match words[1] {
        TEXTURE1D => (
            Neutral::Line,
            srv(
                D3D12_SRV_DIMENSION_TEXTURE1D,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture1D: D3D12_TEX1D_SRV {
                        MipLevels: 1,
                        ..Default::default()
                    },
                },
            ),
        ),
        TEXTURE1D_ARRAY => (
            Neutral::Line,
            srv(
                D3D12_SRV_DIMENSION_TEXTURE1DARRAY,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture1DArray: D3D12_TEX1D_ARRAY_SRV {
                        MipLevels: 1,
                        ArraySize: 1,
                        ..Default::default()
                    },
                },
            ),
        ),
        TEXTURE2D => (
            Neutral::Flat,
            srv(
                D3D12_SRV_DIMENSION_TEXTURE2D,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV {
                        MipLevels: 1,
                        ..Default::default()
                    },
                },
            ),
        ),
        TEXTURE2D_ARRAY => (
            Neutral::Flat,
            srv(
                D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2DArray: D3D12_TEX2D_ARRAY_SRV {
                        MipLevels: 1,
                        ArraySize: 1,
                        ..Default::default()
                    },
                },
            ),
        ),
        TEXTURE3D => (
            Neutral::Volume,
            srv(
                D3D12_SRV_DIMENSION_TEXTURE3D,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture3D: D3D12_TEX3D_SRV {
                        MipLevels: 1,
                        ..Default::default()
                    },
                },
            ),
        ),
        // Promote single cubes to 1-cube arrays to match `srv_desc` and DXIL `TextureCubeArray`.
        TEXTURECUBE | TEXTURECUBE_ARRAY => (
            Neutral::Cube,
            srv(
                D3D12_SRV_DIMENSION_TEXTURECUBEARRAY,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    TextureCubeArray: D3D12_TEXCUBE_ARRAY_SRV {
                        MipLevels: 1,
                        NumCubes: 1,
                        ..Default::default()
                    },
                },
            ),
        ),
        _ => return false,
    };
    let (Some(texture), Some(host)) = (neutral_of(kind), host()) else {
        return false;
    };
    // SAFETY: a slot of our heap and a live immutable process-lifetime stand-in.
    unsafe { host.device.CreateShaderResourceView(texture, Some(&desc), at) };
    crate::shows::wrote(at, Some(texture), "neutral stand-in");
    true
}

/// A texture view that reads zeros with the dimension (and mip and array
/// counts) of the title's description `words`; 2D if it names none.
fn null_like(words: &[u32; 10], at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let Some(desc) = null_like_desc(words) else {
        return null_view(at);
    };
    let Some(host) = host() else { return };
    // SAFETY: a slot of our heap; a null resource is allowed with a desc.
    unsafe {
        host.device
            .CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), at)
    };
    crate::shows::wrote(at, None, "null");
}

/// [`null_like`]'s description; `None` if `words` names no texture
/// dimension. Its channels are normalized whatever the title's format:
/// translated shaders read every texture through a float handle.
fn null_like_desc(words: &[u32; 10]) -> Option<D3D12_SHADER_RESOURCE_VIEW_DESC> {
    const TEXTURES: std::ops::RangeInclusive<u32> = 2..=10;
    if !TEXTURES.contains(&words[1]) {
        return None;
    }
    // One mip, one slice or cube, plane 0: fields a null view still checks.
    let mut w = [0u32; 10];
    w[1] = words[1];
    match words[1] {
        6 => {}
        7 => w[5] = 1,
        3 | 5 | 10 => (w[5], w[7]) = (1, 1),
        _ => w[5] = 1,
    }
    let mut desc = srv_desc(&w);
    desc.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    desc.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    Some(desc)
}

/// A view that reads zeros, for slots whose view the host cannot make.
/// shortcut: slots with no view at all (kind unknown) get this null 2D
/// view; null buffer views there did not stop the world's low-address
/// page faults, so they are not the cause.
pub(super) fn null_view(at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let Some(host) = host() else { return };
    let desc = null_view_desc();
    // SAFETY: a slot of our heap; a null resource is allowed with a desc.
    unsafe {
        host.device
            .CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), at)
    };
    crate::shows::wrote(at, None, "null");
}

/// [`null_view`]'s description.
fn null_view_desc() -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MipLevels: 1,
                ..Default::default()
            },
        },
    }
}

/// Marks the dynamic slots `at..at + n` (from `base` on in `kept`) free
/// and returns what they kept, for the caller to retire; `given` is told,
/// under `next`'s lock, how many of them were taken.
///
/// A list's slots keep nothing (the list holds what they show): what
/// another user of the slots kept goes here, not when the slot is next
/// written. It is taken while the slots still read taken and `next` is
/// held: once they read free, another taker may get them and keep its own
/// resources there, which a later take here would retire from under it.
/// Only slots that were taken are emptied.
fn give_back<T>(
    next: &Mutex<(u32, Vec<bool>)>,
    kept: &[Mutex<Option<T>>],
    base: u32,
    dynamic: u32,
    at: u32,
    n: u32,
    given: impl FnOnce(u32),
) -> Vec<T> {
    let mut old = Vec::new();
    let presize = crate::perf_flags::vec_presize_fast();
    let mut guard = crate::lockzone::lock_zone!(next, "wait: heap next", "hold: heap next");
    let end = at.saturating_add(n).min(dynamic) as usize;
    if let Some(slots) = guard.1.get_mut(at as usize..end) {
        let slots_len = slots.len();
        let mut count = 0;
        for (i, taken) in slots.iter_mut().enumerate() {
            if !*taken {
                continue;
            }
            count += 1;
            let index = (base as usize).saturating_add(at as usize + i);
            if let Some(slot) = kept.get(index)
                && let Some(resource) = crate::lockzone::lock_zone_fine!(slot, "wait: heap kept", "hold: heap kept").take()
            {
                if presize && old.is_empty() {
                    old.reserve((slots_len - i).min(64));
                }
                old.push(resource);
            }
            *taken = false;
        }
        given(count);
    }
    drop(guard);
    old
}

/// Test-only wrapper delegating to [`give_back`] for existing range-release tests.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn release_dynamic_range<T>(
    next: &Mutex<(u32, Vec<bool>)>,
    free: &std::sync::atomic::AtomicU32,
    too_long: &std::sync::atomic::AtomicU32,
    dynamic_base: u32,
    dynamic: u32,
    kept: &[Mutex<Option<T>>],
    first: u32,
    n: u32,
) -> Vec<T> {
    let Some(at) = first.checked_sub(dynamic_base) else {
        return Vec::new();
    };
    give_back(next, kept, dynamic_base, dynamic, at, n, |given| {
        if given > 0 {
            free.fetch_add(given, std::sync::atomic::Ordering::Relaxed);
            too_long.store(u32::MAX, std::sync::atomic::Ordering::Relaxed);
        }
    })
}

/// Gives back a batch of `(first, n)` dynamic slot ranges across two short
/// holds of `next`: hold 1 notes which slots are taken (keeping them reserved
/// so `dynamic()` cannot reallocate them meanwhile), `kept` is drained unlocked
/// into the returned `Vec`, and hold 2 marks the slots free.
#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(test), allow(dead_code))]
fn release_dynamic_batch<T>(
    next: &Mutex<(u32, Vec<bool>)>,
    free: &std::sync::atomic::AtomicU32,
    too_long: &std::sync::atomic::AtomicU32,
    dynamic_base: u32,
    dynamic: u32,
    kept: &[Mutex<Option<T>>],
    ranges: impl IntoIterator<Item = (u32, u32)>,
) -> Vec<T> {
    let presize = crate::perf_flags::vec_presize_fast();
    let ranges = ranges.into_iter();
    let mut taken_runs: Vec<(usize, usize)> = if presize {
        Vec::with_capacity(ranges.size_hint().0.min(256))
    } else {
        Vec::new()
    };
    {
        let guard = next.lock().unwrap_or_else(|e| e.into_inner());
        for (first, n) in ranges {
            let Some(at) = first.checked_sub(dynamic_base) else {
                continue;
            };
            let start = at as usize;
            let end = at.saturating_add(n).min(dynamic) as usize;
            if start >= end {
                continue;
            }
            if let Some(slots) = guard.1.get(start..end) {
                for (offset, &is_taken) in slots.iter().enumerate() {
                    if is_taken {
                        let slot = start + offset;
                        match taken_runs.last_mut() {
                            Some((_, run_end)) if *run_end == slot => *run_end = slot + 1,
                            _ => taken_runs.push((slot, slot + 1)),
                        }
                    }
                }
            }
        }
    }
    if taken_runs.is_empty() {
        return Vec::new();
    }
    taken_runs.sort_unstable();
    let merged: Vec<(usize, usize)> = if presize {
        let mut write = 0usize;
        for read in 1..taken_runs.len() {
            let (s, e) = taken_runs[read];
            if s <= taken_runs[write].1 {
                taken_runs[write].1 = taken_runs[write].1.max(e);
            } else {
                write += 1;
                taken_runs[write] = (s, e);
            }
        }
        taken_runs.truncate(write + 1);
        taken_runs
    } else {
        let mut merged: Vec<(usize, usize)> = Vec::with_capacity(taken_runs.len());
        for (s, e) in taken_runs {
            match merged.last_mut() {
                Some((_, prev_e)) if s <= *prev_e => *prev_e = (*prev_e).max(e),
                _ => merged.push((s, e)),
            }
        }
        merged
    };
    let mut retired = Vec::new();
    for &(s, e) in &merged {
        let from = dynamic_base as usize + s;
        let to = dynamic_base as usize + e;
        for slot in kept.get(from..to).into_iter().flatten() {
            if let Some(old) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
                retired.push(old);
            }
        }
    }
    {
        let mut guard = next.lock().unwrap_or_else(|e| e.into_inner());
        let mut given = 0u32;
        for &(s, e) in &merged {
            if let Some(slots) = guard.1.get_mut(s..e) {
                for taken in slots.iter_mut() {
                    if *taken {
                        *taken = false;
                        given += 1;
                    }
                }
            }
        }
        if given > 0 {
            free.fetch_add(given, std::sync::atomic::Ordering::Relaxed);
            too_long.store(u32::MAX, std::sync::atomic::Ordering::Relaxed);
        }
    }
    retired
}

/// Bitmap-guided single-range dynamic-slot release (`XIAOHU_DESC_RELEASE_BITMAP`):
/// skips locking `kept[index]` mutexes for dynamic slots whose `kept_bits` bit is 0.
#[allow(clippy::too_many_arguments)]
fn give_back_bitmap<T>(
    next: &Mutex<(u32, Vec<bool>)>,
    kept: &[Mutex<Option<T>>],
    kept_bits: &[std::sync::atomic::AtomicU64],
    base: u32,
    dynamic: u32,
    at: u32,
    n: u32,
    given: impl FnOnce(u32),
) -> Vec<T> {
    use std::sync::atomic::Ordering::{Acquire, Release};
    let mut old = Vec::new();
    let mut guard = crate::lockzone::lock_zone!(next, "wait: heap next", "hold: heap next");
    let start = at as usize;
    let end = at.saturating_add(n).min(dynamic) as usize;
    if let Some(slots) = guard.1.get_mut(start..end) {
        let mut count = 0u32;
        let mut cached_word_idx = usize::MAX;
        let mut cached_word = 0u64;
        for (i, taken) in slots.iter_mut().enumerate() {
            if !*taken {
                continue;
            }
            count += 1;
            let rel = start + i;
            let w_idx = rel >> 6;
            if w_idx != cached_word_idx {
                cached_word_idx = w_idx;
                cached_word = kept_bits.get(w_idx).map_or(u64::MAX, |w| w.load(Acquire));
            }
            let bit = 1u64 << (rel & 63);
            if cached_word & bit != 0 {
                let index = (base as usize).saturating_add(rel);
                if let Some(slot) = kept.get(index)
                    && let Some(resource) =
                        crate::lockzone::lock_zone_fine!(slot, "wait: heap kept", "hold: heap kept").take()
                {
                    old.push(resource);
                }
                if let Some(w) = kept_bits.get(w_idx) {
                    w.fetch_and(!bit, Release);
                }
            }
            *taken = false;
        }
        given(count);
    }
    drop(guard);
    old
}

/// Bitmap-guided batched dynamic-slot release (`XIAOHU_DESC_RELEASE_BITMAP`):
/// frees empty-`kept` slots immediately in one `next` lock hold (zero heap
/// allocations, zero `kept` locks) and reserves + drains `kept` only for the
/// exact dynamic slots whose `kept_bits` bit is set, pre-sizing `retired`.
#[allow(clippy::too_many_arguments)]
fn release_dynamic_batch_bitmap<T>(
    next: &Mutex<(u32, Vec<bool>)>,
    free: &std::sync::atomic::AtomicU32,
    too_long: &std::sync::atomic::AtomicU32,
    dynamic_base: u32,
    dynamic: u32,
    kept: &[Mutex<Option<T>>],
    kept_bits: &[std::sync::atomic::AtomicU64],
    ranges: impl IntoIterator<Item = (u32, u32)>,
) -> Vec<T> {
    use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
    let mut kept_slots: Vec<usize> = Vec::new();
    let mut given_now = 0u32;
    {
        let mut guard = next.lock().unwrap_or_else(|e| e.into_inner());
        let mut cached_word_idx = usize::MAX;
        let mut cached_word = 0u64;
        for (first, n) in ranges {
            let Some(at) = first.checked_sub(dynamic_base) else {
                continue;
            };
            let start = at as usize;
            let end = at.saturating_add(n).min(dynamic) as usize;
            if start >= end {
                continue;
            }
            if let Some(slots) = guard.1.get_mut(start..end) {
                for (offset, taken) in slots.iter_mut().enumerate() {
                    if !*taken {
                        continue;
                    }
                    let rel = start + offset;
                    let w_idx = rel >> 6;
                    if w_idx != cached_word_idx {
                        cached_word_idx = w_idx;
                        cached_word = kept_bits.get(w_idx).map_or(u64::MAX, |w| w.load(Acquire));
                    }
                    if cached_word & (1u64 << (rel & 63)) != 0 {
                        // Keep reserved (`*taken = true`) until `kept` is drained below.
                        kept_slots.push(rel);
                    } else {
                        *taken = false;
                        given_now += 1;
                    }
                }
            }
        }
        // Under the lock the slots are given back in: a taker that comes
        // before the kept ones are drained finds them free.
        if given_now > 0 {
            free.fetch_add(given_now, Relaxed);
            too_long.store(u32::MAX, Relaxed);
        }
        if kept_slots.is_empty() {
            return Vec::new();
        }
    }
    kept_slots.sort_unstable();
    kept_slots.dedup();
    let mut retired = Vec::with_capacity(kept_slots.len());
    for &rel in &kept_slots {
        let index = dynamic_base as usize + rel;
        if let Some(slot) = kept.get(index)
            && let Some(old) = slot.lock().unwrap_or_else(|e| e.into_inner()).take()
        {
            retired.push(old);
        }
        if let Some(w) = kept_bits.get(rel >> 6) {
            w.fetch_and(!(1u64 << (rel & 63)), Release);
        }
    }
    {
        let mut guard = next.lock().unwrap_or_else(|e| e.into_inner());
        let mut given_after = 0u32;
        for &rel in &kept_slots {
            if let Some(taken) = guard.1.get_mut(rel)
                && *taken
            {
                *taken = false;
                given_after += 1;
            }
        }
        if given_after > 0 {
            free.fetch_add(given_after, Relaxed);
            too_long.store(u32::MAX, Relaxed);
        }
    }
    retired
}

/// Fast single-lock dynamic-slot release when none of the released slots ever
/// wrote to `HostHeap::kept` (`XIAOHU_RAW_AT_LIST_HELD`): zero temporary `Vec`s,
/// zero sort, zero per-slot `kept` mutex locks, and one `next` lock hold.
fn release_dynamic_batch_no_kept(
    next: &Mutex<(u32, Vec<bool>)>,
    free: &std::sync::atomic::AtomicU32,
    too_long: &std::sync::atomic::AtomicU32,
    dynamic_base: u32,
    dynamic: u32,
    ranges: impl IntoIterator<Item = (u32, u32)>,
) {
    let mut guard = next.lock().unwrap_or_else(|e| e.into_inner());
    let mut given = 0u32;
    for (first, n) in ranges {
        let Some(at) = first.checked_sub(dynamic_base) else {
            continue;
        };
        let start = at as usize;
        let end = at.saturating_add(n).min(dynamic) as usize;
        if let Some(slots) = guard.1.get_mut(start..end) {
            for taken in slots.iter_mut() {
                if *taken {
                    *taken = false;
                    given += 1;
                }
            }
        }
    }
    if given > 0 {
        free.fetch_add(given, std::sync::atomic::Ordering::Relaxed);
        too_long.store(u32::MAX, std::sync::atomic::Ordering::Relaxed);
    }
}
/// The bits under `xiaohu_shader::emit::BYTES_IN_HEAP` of a list's dword for
/// bytes `at` bytes into the heap view, if `at` is on 4 bytes: its units of
/// 16 bytes, and in `BYTES_PLACE` its steps of 4 bytes into the first.
fn placed_units(at: u64) -> Option<u32> {
    let place = xiaohu_shader::emit::BYTES_PLACE;
    at.is_multiple_of(4)
        .then(|| (at / 16) as u32 | ((at % 16 / 4) as u32) << place.trailing_zeros())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The background pre-resolve worker's rule
    /// ([`HostHeap::mirror_heap_slot_preresolve`]): a found copy is
    /// recorded only for a slot that shows that very copy; any other slot
    /// is left to the foreground pass.
    #[test]
    fn heap_pass_preresolve_records_only_the_copy_the_slot_shows() {
        let users = BufferUsers::<u32>::default();
        let mut installed = Installed::<u32>::default();
        let old = Arc::new(1u32);
        // (Equal contents, another copy: identity decides.)
        let replaced = Arc::new(1u32);

        // A slot that shows nothing (never made, made null, refused).
        assert!(!installed.shows(7, &old));

        // Made on `old`: recorded for that slot, and for no other.
        users.publish(&mut installed, 7, Some(old.clone()), None, None);
        assert!(installed.shows(7, &old));
        assert!(!installed.shows(8, &old));

        // The copy of the slot's memory was replaced, the record unchanged:
        // the slot still shows `old`, the lookup finds `replaced`. Deferred.
        assert!(!installed.shows(7, &replaced));

        // After the foreground's rebind the slot shows the new copy.
        users.publish(&mut installed, 7, Some(replaced.clone()), None, None);
        assert!(installed.shows(7, &replaced));
        assert!(!installed.shows(7, &old));

        // Made null since: no copy is recorded for it.
        users.publish(&mut installed, 7, None, None, None);
        assert!(!installed.shows(7, &replaced));
    }

    /// The title lets go of a buffer while a thread of ours makes a slot of a
    /// view of it: the pre-resolve worker, a submission (`super::make_waiting`),
    /// a drain, the heap pass. The buffer outlives the making.
    #[test]
    fn a_buffer_let_go_while_its_slot_is_made_outlives_the_making() {
        if host().is_none() {
            eprintln!("no host GPU; skipped");
            return;
        }
        let heap = HostHeap::new(false, 64).expect("a host view heap");
        for way in 0..4u32 {
            let buffer = crate::resource::test_buffer(4096);
            let mut record = [0u32; 8];
            let handle = record.as_mut_ptr() as u64;
            // (With no description no host copy of the buffer is asked for.)
            assert!(super::super::write_record(handle, View::Shader(buffer as usize, None)));
            let left = std::rc::Rc::new(std::cell::Cell::new(None));
            let told = left.clone();
            super::super::VIEW_FOUND
                .set(Some(Box::new(move || told.set(Some(crate::resource::test_release(buffer))))));
            let index = 5 + way;
            match way {
                0 => {
                    let mut batch = HeapResolveBatch::default();
                    let _ = heap.mirror_heap_slot_preresolve(index, handle, &mut batch);
                    batch.flush(&heap);
                }
                1 => drop(heap.mirror(index, handle, true)),
                2 => heap.remake_apart(index, handle, By::Drain),
                _ => drop(heap.mirror_heap_slot(index, handle)),
            }
            assert_eq!(left.get(), Some(1), "way {way}: the buffer was freed under the making (None: not read held)");
        }
    }

    /// A list's slots are given back while one of them still holds a resource:
    /// the others are counted free from the moment they can be taken, not from
    /// when that resource is let go.
    #[test]
    fn slots_given_back_count_as_free_while_a_kept_one_is_drained() {
        use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
        let next = Mutex::new((0u32, vec![true; 8]));
        let (free, too_long) = (AtomicU32::new(0), AtomicU32::new(2));
        let kept: Vec<Mutex<Option<u32>>> = (0..8).map(|_| Mutex::new(None)).collect();
        *kept[7].lock().unwrap() = Some(7);
        let bits = [AtomicU64::new(1 << 7)];
        std::thread::scope(|scope| {
            // The release waits at the kept slot.
            let held = kept[7].lock().unwrap();
            let release = scope.spawn(|| release_dynamic_batch_bitmap(&next, &free, &too_long, 0, 8, &kept, &bits, [(0, 8)]));
            let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let found = loop {
                let ring = next.lock().unwrap();
                if !ring.1[0] || std::time::Instant::now() > until {
                    break (ring.1.iter().filter(|taken| !**taken).count(), free.load(Relaxed), too_long.load(Relaxed));
                }
                drop(ring);
                std::thread::yield_now();
            };
            // (Let go before anything is asserted: the release waits for it.)
            drop(held);
            assert_eq!(release.join().unwrap(), [7]);
            assert_eq!(found, (7, 7, u32::MAX));
        });
        assert_eq!(free.load(Relaxed), 8);
        assert!(next.lock().unwrap().1.iter().all(|taken| !taken));
    }

    #[test]
    fn heap_pass_slot_bitmap_recovery_keeps_pre_write_membership() {
        use std::sync::atomic::{AtomicU64, Ordering};
        let live = AtomicU64::new(2);
        let mut snapshot = RecoveryWords {
            words: vec![4; 65].into_boxed_slice(),
            captured: vec![0; 2].into_boxed_slice(),
        };
        // Capture a writer's preimage in the second group, then let the
        // reader reach that word after removal and replacement.
        snapshot.capture(64, &live);
        live.store(8, Ordering::Release);
        snapshot.capture(64, &live);
        snapshot.capture(0, &live);
        assert_eq!(snapshot.words[64], 6);
        assert_eq!(snapshot.words[0], 12);
    }

    #[test]
    fn heap_pass_slot_bitmap_matches_dirty_set_across_drains() {
        let mut bitmap = BufferChanges::new(16_387, true);
        let mut original = BufferChanges::new(16_387, false);
        for n in 0..64 {
            for j in 0..n {
                let slot = (j * 4095 + n) % 16_387;
                for changes in [&mut bitmap, &mut original] {
                    changes.insert(slot);
                    changes.insert(slot);
                }
            }
            assert_eq!(bitmap.len(), original.len());
            let got = bitmap.drain();
            let mut expected = original.drain();
            expected.sort_unstable();
            assert_eq!(got, expected);
            assert_eq!(bitmap.len(), 0);
        }
    }

    #[test]
    fn first_pick_compares_with_the_mirrored_slot_even_without_a_cached_pick() {
        let users = Arc::new(BufferUsers::default());
        let _pass = users.read();
        let a = Arc::new(1);
        let b = Arc::new(2);
        // The mirror chose A just before an adjacent take made lookup return B.
        match users.select(Some(&a), Some(b.clone())) {
            Selection::Replace(_permit, Some(selected)) => assert!(Arc::ptr_eq(&selected, &b)),
            _ => panic!("a first pass must replace the stale mirror"),
        }
        assert!(matches!(users.select(Some(&b), Some(b.clone())), Selection::Keep { retry: false, .. }));
        assert!(matches!(users.select(Some(&b), None), Selection::Replace(_, None)));
    }

    #[test]
    fn deferred_refresh_pins_the_slot_until_the_old_list_is_released() {
        let users = Arc::new(BufferUsers::default());
        let (old, _) = crate::host::pix_test_support::mock_host_list();
        let a = Arc::new(1);
        let b = Arc::new(2);
        old.hold(Box::new(users.read()));
        let _next = users.read();
        for wanted in [Some(b.clone()), None] {
            match users.select(Some(&a), wanted) {
                Selection::Keep { shadow: Some(shown), retry: true } => assert!(Arc::ptr_eq(&shown, &a)),
                _ => panic!("an earlier list can still fetch A through this slot"),
            }
        }
        assert!(matches!(users.select(None, Some(b.clone())), Selection::Keep { shadow: None, retry: true }));
        old.release();
        assert!(matches!(users.select(Some(&a), Some(b)), Selection::Replace(_, Some(_))));
    }

    fn retry_view() -> Pending {
        Pending {
            key: 42,
            watch: BufferWatch { read: (0x1020, 8), extent: Some((0x1000, 64)), watch: (0x1000, 0x1040) },
        }
    }

    #[test]
    fn overlapping_readers_handoff_before_the_next_batch_and_replay_on_open_lists() {
        let users = Arc::new(BufferUsers::default());
        let flag = AtomicBool::new(false);
        let stripe = MadeStripe(Mutex::default());
        let a = Arc::new(1);
        let b = Arc::new(2);
        let l1 = users.read();
        let l2 = users.read();
        {
            let mut slot = stripe.0.lock().unwrap();
            users.publish(&mut slot, 7, Some(a.clone()), None, None);
            for _ in 0..2 {
                match users.pick(&mut slot, 7, retry_view(), Some(b.clone()), &flag) {
                    Selection::Keep { shadow: Some(old), retry: true } => assert!(Arc::ptr_eq(&old, &a)),
                    _ => panic!("a live slot must queue a retry"),
                }
            }
        }
        let l3 = users.read();
        let settled = std::cell::Cell::new(false);
        let mut batch = Vec::new();
        handoff_if(&flag, || {
            assert!(stripe.0.try_lock().is_ok());
            assert!(users.pending_rebinds.try_lock().is_ok());
            drop(l1);
            settled.set(true);
        }, || {
            assert!(settled.get());
            assert_eq!(users.state.lock().unwrap().lists, 2);
            let pending = users.pending();
            assert_eq!(pending.len(), 1);
            let mut slot = stripe.0.lock().unwrap();
            assert_eq!(*slot.shown[&7], 1);
            let remake = Again::Rebind(pending[&7], &mut batch);
            users.publish(&mut slot, 7, Some(b.clone()), remake.batch(By::Drain), Some(pending[&7].watch.read));
        });
        assert_eq!(batch, [(b.clone(), 0x1020, 8)]);
        handoff_if(&flag, || panic!("idle submission settled"), || unreachable!());
        for reader in [&l2, &l3, &l3] {
            let mut refresh = Vec::new();
            reader.refreshes(&mut refresh);
            assert_eq!(refresh, batch);
        }
        let l4 = users.read();
        let mut refresh = Vec::new();
        l4.refreshes(&mut refresh);
        assert!(refresh.is_empty());
        let mut slot = stripe.0.lock().unwrap();
        assert!(matches!(users.pick(&mut slot, 7, retry_view(), Some(b.clone()), &flag),
            Selection::Keep { shadow: Some(shown), retry: false } if Arc::ptr_eq(&shown, &b)));
        assert!(!flag.load(Relaxed));
        drop((l2, l3));
        assert!(users.state.lock().unwrap().swaps.is_empty());
    }

    #[test]
    fn pruned_swaps_restore_the_lock_free_write_path() {
        let users = Arc::new(BufferUsers::default());
        let mut installed = Installed::default();
        let old = users.read();
        let mut batch = Vec::new();
        for index in [7, 8] {
            users.publish(&mut installed, index, Some(Arc::new(index)), Some(&mut batch), Some((0x1000, 4)));
        }
        users.publish(&mut installed, 8, None, None, None);
        assert_eq!(users.write_state_locks.load(Relaxed), 1);
        assert!(users.has_swaps());
        let current = users.read();
        drop(old);
        assert!(users.state.lock().unwrap().swaps.is_empty());
        assert!(!users.has_swaps(), "a past generation must not force a state lock");
        users.publish(&mut installed, 7, None, None, None);
        assert!(installed.shown.is_empty());
        assert_eq!(users.write_state_locks.load(Relaxed), 1, "idle title write locked state");
        drop(current);
    }

    #[test]
    fn placed_drain_refreshes_older_lists_and_only_the_current_backing() {
        let users = Arc::new(BufferUsers::default());
        let old = users.read();
        let mut installed = Installed::default();
        let mut batch = Vec::new();
        assert!(Again::<i32>::No.batch(By::Drain).is_none());
        assert!(Again::Placed(&[1], &mut batch).batch(By::Write).is_none());
        let mut drain = |slot, copy| {
            batch.clear();
            let placed = Again::Placed(&[1], &mut batch);
            users.publish(&mut installed, slot, Some(Arc::new(copy)), placed.batch(By::Drain), Some((0x1020, 8)));
            assert_eq!(batch, [(Arc::new(copy), 0x1020, 8)]);
        };
        drain(7, 2);
        let newer = users.read();
        let mut refresh = Vec::new();
        newer.refreshes(&mut refresh);
        assert!(refresh.is_empty());
        old.refreshes(&mut refresh);
        assert_eq!(refresh, [(Arc::new(2), 0x1020, 8)]);
        for copy in 3..=128 {
            drain(7, copy);
        }
        assert_eq!(users.state.lock().unwrap().swaps.len(), 1);
        for reader in [&old, &newer] {
            refresh.clear();
            reader.refreshes(&mut refresh);
            assert_eq!(refresh, [(Arc::new(128), 0x1020, 8)]);
        }
        users.publish(&mut installed, 7, None, None, None);
        refresh.clear();
        old.refreshes(&mut refresh);
        assert!(refresh.is_empty());
    }

    #[test]
    fn stripe_publishes_actual_make_and_retries_a_missing_or_changed_backing() {
        let users = Arc::new(BufferUsers::default());
        let stripe = MadeStripe(Mutex::default());
        let flag = AtomicBool::new(false);
        let (_old, _next) = (users.read(), users.read());
        let b = Arc::new(2);
        let mut slot = stripe.0.lock().unwrap();
        users.publish(&mut slot, 7, Some(Arc::new(1)), None, None);
        users.publish(&mut slot, 8, Some(Arc::new(3)), None, None);
        users.publish(&mut slot, 7, None, None, None);
        assert!(matches!(users.pick(&mut slot, 7, retry_view(), Some(b.clone()), &flag),
            Selection::Keep { shadow: None, retry: true }));
        assert_eq!(users.pending()[&7].key, 42);
        users.publish(&mut slot, 7, Some(b.clone()), None, None);
        assert!(matches!(users.pick(&mut slot, 7, retry_view(), Some(b.clone()), &flag),
            Selection::Keep { shadow: Some(shown), retry: false } if Arc::ptr_eq(&shown, &b)));
        assert!(users.pending().is_empty());
        assert_eq!(*slot.shown[&8], 3);
    }

    #[test]
    fn refusal_is_weak_and_expires_on_either_identity_change() {
        let users = Arc::new(BufferUsers::default());
        let flag = AtomicBool::new(false);
        let (_old, _next) = (users.read(), users.read());
        let mut installed = Installed::default();
        let pending = retry_view();
        let copy = Arc::new(1);
        for (key, wanted) in [(pending.key + 1, copy.clone()), (pending.key, Arc::new(2))] {
            installed.refused.insert(7, (pending.key, Arc::downgrade(&copy)));
            for _ in 0..4 {
                assert!(matches!(users.pick(&mut installed, 7, pending, Some(copy.clone()), &flag),
                    Selection::Keep { shadow: None, retry: false }));
                handoff_if(&flag, || panic!("unchanged refusal settled"), || unreachable!());
            }
            let changed = Pending { key, ..pending };
            assert!(matches!(users.pick(&mut installed, 7, changed, Some(wanted), &flag),
                Selection::Keep { shadow: None, retry: true }));
            assert!(installed.refused.is_empty());
            handoff_if(&flag, || {}, || assert_eq!(users.pending()[&7].key, key));
            assert!(users.pending().is_empty());
        }
        let weak = Arc::downgrade(&copy);
        installed.refused.insert(7, (pending.key, weak.clone()));
        drop(copy);
        assert!(weak.upgrade().is_none());
        // A Weak retains the allocation, so compare the saved address
        // directly to exercise liveness without relying on allocator reuse.
        assert!(!installed.refused(7, pending.key, Some(weak.as_ptr())));
        assert!(installed.refused.is_empty());
        let fresh = Arc::new(1);
        installed.refused.insert(7, (pending.key, weak.clone()));
        assert!(!installed.current(7, pending.key, Some(&fresh)));
        assert!(installed.refused.is_empty());
        installed.refused.insert(7, (pending.key, weak));
        assert!(matches!(users.pick(&mut installed, 7, pending, Some(fresh), &flag),
            Selection::Keep { shadow: None, retry: true }));
        assert!(installed.refused.is_empty());
        assert_eq!(users.pending()[&7].key, pending.key);
    }

    #[test]
    fn padded_descriptor_at_byte_32_does_not_refresh_a_16_byte_buffer() {
        let base = 0x5772_0000_0000u64;
        let width = 16;
        let allocation = 64 * 1024;
        // The registry and change log are process-wide.
        const CHILD: &str = "XIAOHU_TEST_PADDED_BUFFER_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let out = std::process::Command::new(std::env::current_exe().expect("this test binary"))
                .args(["--exact", "descriptor::host::tests::padded_descriptor_at_byte_32_does_not_refresh_a_16_byte_buffer"])
                .env(CHILD, "1")
                .output()
                .expect("the test binary started again");
            let report = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && report.contains("test result: ok. 1 passed;"),
                "{report}\n{}", String::from_utf8_lossy(&out.stderr));
            return;
        }
        crate::shadow::register(1, base, width);
        let span = crate::shadow::extent(base).expect("registered buffer");
        assert_eq!(span, (base, 16));
        // A raw SRV at dword eight passes the host allocation check.
        assert!(buffer_view_ok(DXGI_FORMAT_R32_TYPELESS, 8, 1, 0, true, allocation, false));
        let mut resource = [0; 14];
        resource[0] = 1;
        resource[4] = width as u32;
        let mut desc = [0; 16];
        desc[0] = DXGI_FORMAT_R32_TYPELESS.0 as u32;
        desc[1] = 1;
        desc[6] = 1;
        desc[8] = 1;
        desc[10] = base as u32;
        desc[11] = (base >> 32) as u32;
        let read = |first| {
            let mut words = desc;
            words[4] = first;
            buffer_watch(&View::Placed(false, resource, words)).unwrap()
        };
        let offset = |address| crate::shadow::logical_offset(span, address);
        let outside = read(8);
        assert_eq!(outside.read, (base + 32, 4));
        assert_eq!(outside.checked_read(offset), None);
        assert_eq!(outside.watch, (base, base + 36));
        assert_eq!(read(0).checked_read(offset), Some((base, 4)));
        crate::shadow::unregister(1, base);
    }

    #[test]
    fn heap_pass_slot_bitmap_full_union_keeps_clean_live_and_dirty_removed_slots() {
        use std::sync::atomic::AtomicU64;
        let mut bitmap = BufferChanges::new(131, true);
        let live = [AtomicU64::new(1 | (1 << 63)), AtomicU64::new(1), AtomicU64::new(4)];
        for slot in [130, 65, 2, 65] {
            bitmap.insert(slot);
        }
        let (snapshot, written) = bitmap.take_live_and_written(&live);
        assert_eq!(slots_from_words(&snapshot), [0, 2, 63, 64, 65, 130]);
        assert_eq!(written, [2, 65, 130]);
        assert!(bitmap.drain().is_empty());
        bitmap.insert(2);
        assert_eq!(bitmap.drain(), [2]);
        let (snapshot2, written2) = bitmap.take_live_and_written(&live);
        assert_eq!(slots_from_words(&snapshot2), [0, 63, 64, 130]);
        assert!(written2.is_empty());
    }

    #[test]
    fn heap_pass_slot_bitmap_overflow_snapshot_survives_later_writes() {
        use std::sync::atomic::{AtomicU64, Ordering};

        // Slot 4096 is the only member of the partial final summary group.
        let live: Vec<_> = (0..65).map(|_| AtomicU64::new(0)).collect();
        live[63].store(1 << 63, Ordering::Relaxed);
        let mut dirty = BufferChanges::new(4097, true);
        dirty.insert(64);
        dirty.insert(4096);
        let snapshot = dirty.take_live_words(&live);
        assert_eq!(dirty.len(), 0);

        // Writers can run after collection and before expansion of the snapshot.
        live[63].store(0, Ordering::Relaxed);
        live[0].store(1, Ordering::Relaxed);
        for slot in [4096, 0, 4095, 4096] {
            dirty.insert(slot);
        }
        assert_eq!(slots_from_words(&snapshot), [64, 4095, 4096]);
        assert_eq!(dirty.len(), 3);
        assert_eq!(dirty.drain(), [0, 4095, 4096]);
        assert_eq!(slots_from_words(&dirty.take_live_words(&live)), [0]);
    }

    #[test]
    fn heap_words_name_bytes_on_4_bytes_as_shaders_read_them() {
        // How translated shaders read a heap word's bytes (`heap_bytes` in xiaohu-shader's `emit::lower`).
        let read = |word: u32| word << 4 | (word >> 26 & 0xC);
        for at in [0u64, 4, 8, 12, 16, 20, 28, 0x1230, 0x123c, 0x7ffe_fffc] {
            let units = placed_units(at).unwrap_or_else(|| panic!("{at:#x} is on 4 bytes"));
            let word = xiaohu_shader::emit::BYTES_IN_HEAP | units;
            assert_eq!(u64::from(read(word)), at, "word {word:#010x} for byte {at:#x}");
            assert_eq!(units & 0x0fff_ffff, (at / 16) as u32, "units of byte {at:#x}");
        }
        assert_eq!(placed_units(0x18), Some(2 << 28 | 1));
        for at in [1u64, 2, 6, 0x1232] {
            assert_eq!(placed_units(at), None, "byte {at:#x} is off 4");
        }
    }

    /// A view of an object shows it until it ends; one of an address only
    /// while the slot's resource is still the copy of what lies there.
    #[test]
    fn a_slot_shows_what_its_view_names_by_the_kind_of_the_view() {
        let shows = |view: &View, copied: Option<u64>, written: Option<u64>| {
            still_shows(view, |at| copied == Some(at), |at| written == Some(at))
        };
        // Views of objects: no address is asked about.
        let object = [View::Shader(0x10, None), View::Unordered(0x10, 0, None)];
        assert!(object.iter().all(|view| shows(view, None, None)));

        let constant = View::Constant(0x9000, 256);
        assert!(shows(&constant, Some(0x9000), None));
        assert!(!shows(&constant, None, Some(0x9000)));

        // A texture placed at an address above 4 GiB: the host texture written there.
        let mut desc = [0; 16];
        (desc[10], desc[11]) = (0x9000, 0x2);
        let mut resource = [0; 14];
        resource[0] = 3;
        let texture = View::Placed(false, resource, desc);
        assert!(shows(&texture, None, Some(0x2_0000_9000)));
        assert!(!shows(&texture, Some(0x2_0000_9000), None));
    }

    /// The pass that lets go of a replaced alias pool's resources makes no
    /// slot of a record that names a title texture: only buffer views, which
    /// a pass that is no draw leaves null, go on to the making.
    #[test]
    fn a_view_of_a_title_texture_is_told_from_one_of_buffer_memory() {
        let (mut texture, mut buffer) = ([0; 14], [0; 14]);
        (texture[0], buffer[0]) = (3, 1);
        let of_textures = [
            View::Shader(0x10, None),
            View::Unordered(0x10, 0, None),
            View::Placed(false, texture, [0; 16]),
            View::Placed(true, texture, [0; 16]),
        ];
        assert!(of_textures.iter().all(names_title_texture));
        let others = [
            View::Constant(0x9000, 256),
            View::Placed(false, buffer, [0; 16]),
            View::Placed(true, buffer, [0; 16]),
            View::Sampler([0; 13]),
            View::ConsoleSampler([0; 27]),
        ];
        assert!(!others.iter().any(names_title_texture));
        // What is left to the making is left for a draw.
        assert!(others[..3].iter().all(View::is_buffer));
    }

    #[test]
    fn typed_views_reach_the_ray_tile_lists_overflow_within_their_copy() {
        // The fog's two-class ray-tile list: 7200 R32 entries, 80 written past them.
        let count = with_slack(7200, 4);
        assert!(count >= 7280);
        // Still bounded by the host copy: a 64 KiB owned copy, and a copy of the view's size.
        assert_eq!(elements_inside(0, count, 4, 1 << 16), count);
        assert_eq!(elements_inside(0, count, 4, 28800), 7200);
        // An empty view stays empty.
        assert_eq!(with_slack(0, 4), 0);
    }

    #[test]
    fn only_a_view_the_title_made_empty_has_no_elements_on_the_host() {
        // World-entry raw unordered view: 0 elements, well inside its host copy.
        let (first, count) = (10891968, 0);
        assert_eq!(raw_window(0, first, count, 4), Some((first, 0, 0)));
        assert_eq!(elements_inside(first, count, 4, 182452224), 0);
        assert_eq!(
            refusal(DXGI_FORMAT_R32_TYPELESS, first, count, true, 4, 182452224),
            buffer_null::NO_ELEMENTS
        );
        // Clipping to the copy never makes a view empty: one past the end
        // keeps the title's count (and is refused as past the end).
        assert_eq!(elements_inside(182452224 / 4, 16, 4, 182452224), 16);
        assert_eq!(elements_inside(182452224 / 4 - 1, 16, 4, 182452224), 1);
    }

    #[test]
    fn dynamic_slot_refusals_warn_first_and_every_1024th() {
        assert!(dynamic_refusal_due(1));
        assert!(!dynamic_refusal_due(2));
        assert!(!dynamic_refusal_due(1023));
        assert!(dynamic_refusal_due(1024));
        assert!(!dynamic_refusal_due(1025));
        assert!(dynamic_refusal_due(2048));
    }

    #[test]
    fn zero_size_or_zero_address_cbv_is_null() {
        let zero_size = constant_view_desc(0x1000_0000, 0, 0x2000_0000);
        assert_eq!(zero_size.BufferLocation, 0);
        assert_eq!(zero_size.SizeInBytes, 0);

        let zero_addr = constant_view_desc(0, 512, 0x2000_0000);
        assert_eq!(zero_addr.BufferLocation, 0);
        assert_eq!(zero_addr.SizeInBytes, 0);

        let both_zero = constant_view_desc(0, 0, 0);
        assert_eq!(both_zero.BufferLocation, 0);
        assert_eq!(both_zero.SizeInBytes, 0);
    }

    #[test]
    fn valid_cbv_rounds_to_256_and_caps_at_64k() {
        let small = constant_view_desc(0x1000_0000, 1, 0x2000_0100);
        assert_eq!(small.BufferLocation, 0x2000_0100);
        assert_eq!(small.SizeInBytes, 256);

        let exact = constant_view_desc(0x1000_0000, 512, 0x2000_0200);
        assert_eq!(exact.BufferLocation, 0x2000_0200);
        assert_eq!(exact.SizeInBytes, 512);

        let oversized = constant_view_desc(0x1000_0000, 128 << 10, 0x2000_0400);
        assert_eq!(oversized.BufferLocation, 0x2000_0400);
        assert_eq!(oversized.SizeInBytes, 64 << 10);
    }

    #[test]
    fn null_buffer_uav_uses_raw_for_raw_and_structured_and_typed_for_typed() {
        // Raw buffer UAV -> R32_TYPELESS + FLAG_RAW
        let mut raw_words = [0u32; 10];
        raw_words[0] = DXGI_FORMAT_R32_TYPELESS.0 as u32;
        raw_words[1] = D3D12_UAV_DIMENSION_BUFFER.0 as u32;
        raw_words[8] = D3D12_BUFFER_UAV_FLAG_RAW.0 as u32;
        let d_raw = null_uav_buffer_desc(&View::Unordered(0, 0, Some(raw_words)));
        assert_eq!(d_raw.Format, DXGI_FORMAT_R32_TYPELESS);
        assert_eq!(d_raw.ViewDimension, D3D12_UAV_DIMENSION_BUFFER);
        // SAFETY: buffer UAV union member.
        let b_raw = unsafe { d_raw.Anonymous.Buffer };
        assert_eq!(b_raw.Flags, D3D12_BUFFER_UAV_FLAG_RAW);
        assert_eq!(b_raw.NumElements, 1);

        // Structured buffer UAV (Format UNKNOWN + StructureByteStride > 0) -> R32_TYPELESS + FLAG_RAW
        let mut struct_words = [0u32; 10];
        struct_words[0] = DXGI_FORMAT_UNKNOWN.0 as u32;
        struct_words[1] = D3D12_UAV_DIMENSION_BUFFER.0 as u32;
        struct_words[5] = 16; // StructureByteStride
        let d_struct = null_uav_buffer_desc(&View::Unordered(0, 0, Some(struct_words)));
        assert_eq!(d_struct.Format, DXGI_FORMAT_R32_TYPELESS);
        // SAFETY: buffer UAV union member.
        let b_struct = unsafe { d_struct.Anonymous.Buffer };
        assert_eq!(b_struct.Flags, D3D12_BUFFER_UAV_FLAG_RAW);
        assert_eq!(b_struct.NumElements, 1);

        // None desc -> R32_TYPELESS + FLAG_RAW
        let d_none = null_uav_buffer_desc(&View::Unordered(0, 0, None));
        assert_eq!(d_none.Format, DXGI_FORMAT_R32_TYPELESS);
        // SAFETY: buffer UAV union member.
        assert_eq!(unsafe { d_none.Anonymous.Buffer }.Flags, D3D12_BUFFER_UAV_FLAG_RAW);

        // Typed float buffer UAV (Format R32_FLOAT, stride 0, flags 0) -> typed R32_FLOAT
        let mut typed_words = [0u32; 10];
        typed_words[0] = DXGI_FORMAT_R32_FLOAT.0 as u32;
        typed_words[1] = D3D12_UAV_DIMENSION_BUFFER.0 as u32;
        let d_typed = null_uav_buffer_desc(&View::Unordered(0, 0, Some(typed_words)));
        assert_eq!(d_typed.Format, DXGI_FORMAT_R32_FLOAT);
        assert_eq!(d_typed.ViewDimension, D3D12_UAV_DIMENSION_BUFFER);
        // SAFETY: buffer UAV union member.
        assert_eq!(unsafe { d_typed.Anonymous.Buffer }.Flags, D3D12_BUFFER_UAV_FLAG_NONE);

        // Typed integer buffer UAV (Format R32_UINT, stride 0, flags 0) -> typed R32_UINT
        typed_words[0] = DXGI_FORMAT_R32_UINT.0 as u32;
        let d_typed_uint = null_uav_buffer_desc(&View::Unordered(0, 0, Some(typed_words)));
        assert_eq!(d_typed_uint.Format, DXGI_FORMAT_R32_UINT);
        assert_eq!(d_typed_uint.ViewDimension, D3D12_UAV_DIMENSION_BUFFER);
        // SAFETY: buffer UAV union member.
        assert_eq!(unsafe { d_typed_uint.Anonymous.Buffer }.Flags, D3D12_BUFFER_UAV_FLAG_NONE);
    }

    #[test]
    fn srv_desc_promotes_texturecube_to_single_cube_array() {
        let min_lod_bits = 1.5_f32.to_bits();
        let mut words = [0u32; 10];
        words[0] = DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32;
        words[1] = D3D12_SRV_DIMENSION_TEXTURECUBE.0 as u32;
        words[2] = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
        words[4] = 2; // MostDetailedMip
        words[5] = 6; // MipLevels
        words[6] = min_lod_bits; // ResourceMinLODClamp (TextureCube)

        let desc = srv_desc(&words);
        assert_eq!(desc.ViewDimension, D3D12_SRV_DIMENSION_TEXTURECUBEARRAY);
        // SAFETY: checked ViewDimension is TEXTURECUBEARRAY.
        let arr = unsafe { desc.Anonymous.TextureCubeArray };
        assert_eq!(arr.MostDetailedMip, 2);
        assert_eq!(arr.MipLevels, 6);
        assert_eq!(arr.First2DArrayFace, 0);
        assert_eq!(arr.NumCubes, 1);
        assert_eq!(arr.ResourceMinLODClamp.to_bits(), min_lod_bits);
    }

    #[test]
    fn element_srv_4gib_guard_triggers_only_on_windows_without_options22() {
        // Exactly at 0xFFFF_FFC0 is accepted; 0xFFFF_FFF0 exceeds limit.
        assert!(!exceeds_element_srv_limit(0, 0x3FFF_FFF0, 4, false, false));
        assert!(exceeds_element_srv_limit(0, 0x3FFF_FFFC, 4, false, false));
        assert!(exceeds_element_srv_limit(1 << 30, 16, 4, false, false));
        // Supported D3D12_OPTIONS22 byte-offset views or Wine bypass the 4 GiB element cap.
        assert!(!exceeds_element_srv_limit(1 << 30, 16, 4, true, false));
        assert!(!exceeds_element_srv_limit(1 << 30, 16, 4, false, true));
    }

    #[test]
    fn release_drains_kept_before_freeing_slots_and_batch_deduplicates() {
        use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

        let dynamic_base = 10u32;
        let dynamic = 8u32;
        let next = Mutex::new((0u32, vec![true; dynamic as usize]));
        let free = AtomicU32::new(0);
        let too_long = AtomicU32::new(3);
        let kept: Vec<Mutex<Option<u32>>> = (0..(dynamic_base + dynamic) as usize)
            .map(|i| Mutex::new(Some(i as u32)))
            .collect();

        // Mark slot 5 already free while still holding a value to prove release
        // never wipes `kept` of an already-free slot.
        next.lock().unwrap().1[5] = false;
        free.store(1, Relaxed);

        // Single-range release of slots [dynamic_base + 1 .. dynamic_base + 3).
        let retired = release_dynamic_range(
            &next,
            &free,
            &too_long,
            dynamic_base,
            dynamic,
            &kept,
            dynamic_base + 1,
            2,
        );
        assert_eq!(retired, vec![11, 12]);
        assert_eq!(free.load(Relaxed), 3);
        assert_eq!(too_long.load(Relaxed), u32::MAX);
        assert!(kept[11].lock().unwrap().is_none());
        assert!(kept[12].lock().unwrap().is_none());
        assert_eq!(*kept[10].lock().unwrap(), Some(10));
        assert_eq!(*kept[13].lock().unwrap(), Some(13));
        assert!(!next.lock().unwrap().1[1] && !next.lock().unwrap().1[2]);

        // Releasing a slot below `dynamic_base` is a no-op.
        let none = release_dynamic_range(&next, &free, &too_long, dynamic_base, dynamic, &kept, 4, 2);
        assert!(none.is_empty());
        assert_eq!(*kept[4].lock().unwrap(), Some(4));

        // Batch release with duplicate/overlapping ranges and an already-free slot (5):
        // each taken slot is drained and counted once; already-free slot 5 keeps its value.
        too_long.store(2, Relaxed);
        let batch = release_dynamic_batch(
            &next,
            &free,
            &too_long,
            dynamic_base,
            dynamic,
            &kept,
            [
                (dynamic_base + 3, 2),
                (dynamic_base + 4, 3), // overlaps 4, covers free slot 5, taken slot 6
                (dynamic_base + 3, 2), // duplicate
            ],
        );
        assert_eq!(batch, vec![13, 14, 16]);
        assert_eq!(free.load(Relaxed), 6);
        assert_eq!(too_long.load(Relaxed), u32::MAX);
        assert!(kept[13].lock().unwrap().is_none());
        assert!(kept[14].lock().unwrap().is_none());
        assert_eq!(*kept[15].lock().unwrap(), Some(15), "already-free slot must not be wiped");
        assert!(kept[16].lock().unwrap().is_none());
        assert_eq!(*kept[17].lock().unwrap(), Some(17));
        assert!(next.lock().unwrap().1[7]);
    }

    #[test]
    fn hot3a_release_dynamic_batch_no_kept_matches_and_microbench() {
        use std::hint::black_box;
        use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
        use std::time::Instant;

        let dynamic_base = 100u32;
        let dynamic = 2048u32;
        let ranges: Vec<(u32, u32)> = (0..64u32).map(|i| (dynamic_base + i * 16, 16)).collect();

        // Correctness: `release_dynamic_batch_no_kept` frees exact same slots and counts as `release_dynamic_batch`.
        let next_a = Mutex::new((0u32, vec![true; dynamic as usize]));
        let free_a = AtomicU32::new(0);
        let too_a = AtomicU32::new(5);
        let kept_a: Vec<Mutex<Option<u32>>> = (0..(dynamic_base + dynamic) as usize)
            .map(|_| Mutex::new(None))
            .collect();
        let retired = release_dynamic_batch(&next_a, &free_a, &too_a, dynamic_base, dynamic, &kept_a, ranges.iter().copied());
        assert!(retired.is_empty());

        let next_b = Mutex::new((0u32, vec![true; dynamic as usize]));
        let free_b = AtomicU32::new(0);
        let too_b = AtomicU32::new(5);
        release_dynamic_batch_no_kept(&next_b, &free_b, &too_b, dynamic_base, dynamic, ranges.iter().copied());
        assert_eq!(next_a.lock().unwrap().1, next_b.lock().unwrap().1);
        assert_eq!(free_a.load(Relaxed), free_b.load(Relaxed));
        assert_eq!(too_a.load(Relaxed), too_b.load(Relaxed));

        // Microbench: 64 ranges x 16 slots = 1,024 slots/list clear.
        let iters = 2_000usize;
        let t_old = Instant::now();
        for _ in 0..iters {
            {
                let mut g = next_a.lock().unwrap();
                for &(f, n) in &ranges {
                    let s = (f - dynamic_base) as usize;
                    g.1[s..s + n as usize].fill(true);
                }
            }
            let r = release_dynamic_batch(
                &next_a,
                &free_a,
                &too_a,
                dynamic_base,
                dynamic,
                &kept_a,
                black_box(ranges.as_slice()).iter().copied(),
            );
            black_box(r.len());
        }
        let dt_old = t_old.elapsed();

        let t_new = Instant::now();
        for _ in 0..iters {
            {
                let mut g = next_b.lock().unwrap();
                for &(f, n) in &ranges {
                    let s = (f - dynamic_base) as usize;
                    g.1[s..s + n as usize].fill(true);
                }
            }
            release_dynamic_batch_no_kept(
                &next_b,
                &free_b,
                &too_b,
                dynamic_base,
                dynamic,
                black_box(ranges.as_slice()).iter().copied(),
            );
        }
        let dt_new = t_new.elapsed();
        eprintln!(
            "BENCH_HOT3A release_dynamic_no_kept (64x16=1024 slots, {iters} clears): old_with_kept={:.2} us/clear new_no_kept={:.2} us/clear speedup={:.1}x",
            dt_old.as_nanos() as f64 / (iters as f64 * 1000.0),
            dt_new.as_nanos() as f64 / (iters as f64 * 1000.0),
            dt_old.as_secs_f64() / dt_new.as_secs_f64().max(1e-9),
        );
    }

    #[test]
    fn null_placed_zero_and_slot_history_classification() {
        use crate::texevents::StandinSlot;

        // XIAOHU_NULL_PLACED_ZERO only skips neutral stand-in when enabled and addr == 0.
        assert!(!skip_neutral_for_addr(0, false));
        assert!(skip_neutral_for_addr(0, true));
        assert!(!skip_neutral_for_addr(0x1000_0000, true));
        assert!(!skip_neutral_for_addr(crate::mips::HANDLE | 1, true));

        // Slot history classification over a 300-frame window.
        assert_eq!(classify_last_real_word(0, 500), StandinSlot::FirstTime);
        assert_eq!(classify_last_real_word(450, 500), StandinSlot::ReshownReal);
        assert_eq!(classify_last_real_word(200, 500), StandinSlot::ReshownReal);
        assert_eq!(classify_last_real_word(199, 500), StandinSlot::FirstTime);
        assert_eq!(classify_last_real_word(450 | 0x8000_0000, 500), StandinSlot::FreedReuse);
        assert_eq!(classify_last_real_word(199 | 0x8000_0000, 500), StandinSlot::FirstTime);
    }

    #[test]
    fn a_null_unordered_buffer_view_is_raw_where_its_view_is() {
        // Format, dimension (buffer), first element, count, stride, counter, flags.
        let uav = |format, stride, flags| View::Unordered(0, 0, Some([format, 1, 0, 0, 64, stride, 0, 0, flags, 0]));
        let placed = |format, stride, flags| {
            let mut d = [0u32; 16];
            d[..10].copy_from_slice(&[format, 1, 0, 0, 64, stride, 0, 0, flags, 0]);
            let mut resource = [0u32; 14];
            resource[0] = 1;
            View::Placed(true, resource, d)
        };
        let is_raw = |d: D3D12_UNORDERED_ACCESS_VIEW_DESC| {
            assert_eq!(d.ViewDimension, D3D12_UAV_DIMENSION_BUFFER);
            // SAFETY: a buffer view's union member.
            let b = unsafe { d.Anonymous.Buffer };
            let raw = b.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0;
            if raw {
                assert_eq!(d.Format, DXGI_FORMAT_R32_TYPELESS, "a raw view is R32_TYPELESS");
                assert!(b.NumElements > 0);
            } else {
                assert_ne!(d.Format, DXGI_FORMAT_UNKNOWN, "a typed view has a format");
            }
            raw
        };
        assert!(is_raw(null_uav_buffer_desc(&uav(39, 0, 1))), "raw (R32_TYPELESS, RAW)");
        assert!(is_raw(null_uav_buffer_desc(&uav(0, 16, 0))), "structured");
        assert!(is_raw(null_uav_buffer_desc(&placed(39, 0, 1))), "placed raw");
        assert!(is_raw(null_uav_buffer_desc(&placed(0, 8, 0))), "placed structured");
        assert!(!is_raw(null_uav_buffer_desc(&uav(42, 0, 0))), "typed R32_UINT");
        assert!(!is_raw(null_uav_buffer_desc(&uav(2, 0, 0))), "typed R32G32B32A32_FLOAT");
        // A view with no description (`View::Unordered(.., None)` over a
        // buffer) is taken as raw.
        let bare = View::Unordered(0, 0, None);
        assert!(is_raw(null_uav_buffer_desc(&bare)), "no description");
        assert_eq!(super::null_kind_buf_uav(&bare), super::NULL_KIND_BUF_UAV_RAW);
        assert_eq!(super::null_kind_buf_uav(&uav(42, 0, 0)), super::NULL_KIND_BUF_UAV);
        assert_eq!(super::null_kind_buf_uav(&uav(2, 0, 0)), super::NULL_KIND_BUF_UAV_FLOAT);
    }

    #[test]
    fn raw_view_elements_checks_alignment_minimum_and_buffer_width() {
        assert_eq!(super::raw_view_elements(0, 64, Some(64)), Some((0, 16)));
        assert_eq!(super::raw_view_elements(16, 48, Some(64)), Some((4, 12)));
        assert_eq!(super::raw_view_elements(16, 128, Some(64)), Some((4, 12)), "clamped to buffer width");
        assert_eq!(super::raw_view_elements(4, 64, Some(128)), None, "offset not 16-byte aligned");
        assert_eq!(super::raw_view_elements(0, 3, Some(64)), None, "sub-dword length");
        assert_eq!(super::raw_view_elements(0, 3, None), None, "sub-dword length without width");
        assert_eq!(super::raw_view_elements(64, 16, Some(64)), None, "offset at buffer end");
        assert_eq!(super::raw_view_elements(80, 16, Some(64)), None, "offset past buffer end");
        assert_eq!(super::raw_view_elements(60, 16, Some(64)), None, "unaligned offset near end");
        assert_eq!(super::raw_view_elements(48, 16, Some(51)), None, "tail shorter than 4 bytes");
        assert_eq!(super::raw_view_elements(0, u64::from(u32::MAX) * 8, None), Some((0, u32::MAX)));
    }

    /// An unordered view of the title's: format, dimension, then zeros (a
    /// typed buffer view, or a texture view of mip 0).
    fn unordered(format: u32, dimension: u32) -> View {
        View::Unordered(0, 0, Some([format, dimension, 0, 0, 0, 0, 0, 0, 0, 0]))
    }

    /// The null unordered view standing for `view`, as `null_for` makes it.
    fn null_unordered(view: &View) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
        let (buffer, dimension) = match view {
            View::Unordered(_, _, desc) => (desc.is_some_and(|d| d[1] == 1), desc.map(|d| d[1])),
            View::Placed(true, resource, desc) => (resource[0] == 1, Some(desc[1])),
            _ => panic!("not an unordered view"),
        };
        if buffer { null_uav_buffer_desc(view) } else { null_uav_desc(dimension, unordered_format(view)) }
    }

    /// An unordered view's description as dwords, without the last, which
    /// no member of its union reaches.
    fn words(desc: &D3D12_UNORDERED_ACCESS_VIEW_DESC) -> [u32; 9] {
        let mut words = [0; 9];
        words.copy_from_slice(&view_words(desc)[..9]);
        words
    }

    /// The raw null unordered buffer view: R32_TYPELESS, a buffer, one
    /// element, raw.
    const RAW_NULL: [u32; 9] = [39, 1, 0, 0, 1, 0, 0, 0, 1];

    /// The channel class of each view format: float for the float,
    /// normalized, depth and typeless ones, unsigned and signed for the
    /// integer ones, none for no format and for the formats no unordered
    /// view has (block-compressed, video, numbers that are no format).
    #[test]
    fn a_view_format_has_the_channel_class_shaders_take_it_in() {
        use Channels::{Float, Signed, Unsigned};
        let all = |formats: &[u32], class| {
            for &f in formats {
                assert_eq!(channels(f), class, "format {f}");
            }
        };
        // FLOAT: R32G32B32A32, R32G32B32, R16G16B16A16, R32G32, R11G11B10,
        // R16G16, R32, R16, R9G9B9E5, the console's 10-bit float colours.
        all(&[2, 6, 10, 16, 26, 34, 41, 54, 67, 116, 117], Some(Float));
        // UNORM: R16G16B16A16, R10G10B10A2, R8G8B8A8, R16G16, R8G8, R16, R8,
        // A8, B5G6R5, B5G5R5A1, B8G8R8A8, B8G8R8X8, B4G4R4A4.
        all(&[11, 24, 28, 35, 49, 56, 61, 65, 85, 86, 87, 88, 115], Some(Float));
        // SNORM, then sRGB.
        all(&[13, 31, 37, 51, 58, 63], Some(Float));
        all(&[29, 91, 93], Some(Float));
        // UINT, then SINT.
        all(&[3, 7, 12, 17, 25, 30, 36, 42, 50, 57, 62], Some(Unsigned));
        all(&[4, 8, 14, 18, 32, 38, 43, 52, 59, 64], Some(Signed));
        // Depth, as the colour a shader reads it as (D32_FLOAT_S8X24_UINT,
        // R32_FLOAT_X8X24, D32_FLOAT, D24_UNORM_S8_UINT, R24_UNORM_X8,
        // D16_UNORM, the console's D16_UNORM_S8_UINT and R16_UNORM_X8);
        // the stencil planes (X32_G8X24_UINT, X24_G8_UINT, the console's
        // X16_G8_UINT).
        all(&[20, 21, 40, 45, 46, 55, 118, 119], Some(Float));
        all(&[22, 47, 120], Some(Unsigned));
        // Typeless: read as floats.
        all(&[1, 5, 9, 15, 19, 23, 27, 33, 39, 44, 48, 53, 60, 90, 92], Some(Float));
        // None, R1, the packed 4:2:2 pair, block-compressed (BC1 to BC5,
        // BC6H, BC7), video, and numbers past the formats.
        all(&[0, 66, 68, 69], None);
        all(&(70..=84).chain(94..=114).chain(121..=300).collect::<Vec<_>>(), None);
    }

    /// The null standing for an unordered view has the dimension of the
    /// view and channels of its format's class, for a typed buffer view and
    /// for a texture view of every dimension (1D, 1D array, 2D, 2D array,
    /// 3D): float where the view's are float or normalized, unsigned where
    /// they are integers. Nothing else of the description moves with the
    /// format.
    #[test]
    fn a_null_unordered_view_has_the_dimension_and_channel_class_of_its_view() {
        // The description's words past the format, by dimension: a typed
        // buffer of no elements; one slice of an array; every slice of a 3D
        // texture.
        let rest = |dimension: u32| -> [u32; 8] {
            match dimension {
                3 | 5 => [dimension, 0, 0, 1, 0, 0, 0, 0],
                8 => [dimension, 0, 0, u32::MAX, 0, 0, 0, 0],
                _ => [dimension, 0, 0, 0, 0, 0, 0, 0],
            }
        };
        for dimension in [1, 2, 3, 4, 5, 8] {
            // R16G16B16A16_FLOAT, R11G11B10_FLOAT, R8G8B8A8_UNORM, sRGB,
            // R16_SNORM, B5G5R5A1_UNORM, D32_FLOAT, R32_TYPELESS (not raw),
            // R8G8B8A8_TYPELESS: R32_FLOAT. R32_UINT, R16G16B16A16_UINT,
            // R8_UINT, a stencil plane, and the signed R32_SINT and
            // R16G16B16A16_SINT (no handle is signed): R32_UINT.
            let float = [10, 26, 28, 29, 58, 86, 40, 39, 27].map(|f| (f, DXGI_FORMAT_R32_FLOAT));
            let unsigned = [42, 12, 62, 47, 43, 14].map(|f| (f, DXGI_FORMAT_R32_UINT));
            for (format, null) in float.into_iter().chain(unsigned) {
                let desc = null_unordered(&unordered(format, dimension));
                assert_eq!(desc.Format, null, "format {format}, dimension {dimension}");
                assert_eq!(words(&desc)[1..], rest(dimension), "format {format}, dimension {dimension}");
            }
        }
        // A view the title placed: its description's format, or the
        // resource description's where it names none.
        let placed = |resource_dimension: u32, resource_format: u32, format: u32, dimension: u32| {
            let mut resource = [0u32; 14];
            (resource[0], resource[8]) = (resource_dimension, resource_format);
            let mut desc = [0u32; 16];
            (desc[0], desc[1]) = (format, dimension);
            View::Placed(true, resource, desc)
        };
        // (Resource dimensions: 1 a buffer, 3 a 2D texture, 4 a 3D one.)
        let (float, unsigned) = (DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_UINT);
        assert_eq!(null_unordered(&placed(3, 10, 0, 4)).Format, float, "the resource's R16G16B16A16_FLOAT");
        assert_eq!(null_unordered(&placed(3, 10, 42, 4)).Format, unsigned, "the view's R32_UINT");
        assert_eq!(null_unordered(&placed(4, 42, 10, 8)).Format, float, "the view's R16G16B16A16_FLOAT");
        assert_eq!(null_unordered(&placed(4, 42, 10, 8)).ViewDimension, D3D12_UAV_DIMENSION_TEXTURE3D);
        assert_eq!(null_unordered(&placed(1, 0, 2, 1)).Format, float, "a typed buffer view, R32G32B32A32_FLOAT");
        assert_eq!(null_unordered(&placed(1, 0, 2, 1)).ViewDimension, D3D12_UAV_DIMENSION_BUFFER);
    }

    /// Where the title's view names no format, or one of no known class,
    /// the null is the one made before the class was looked at: R32_UINT in
    /// the view's dimension, 2D if it names none, and a raw buffer view for
    /// a buffer view with no description.
    #[test]
    fn a_null_unordered_view_of_no_known_channel_class_is_unsigned_as_before() {
        const R32_UINT: u32 = 42;
        // No description: of a texture, of a buffer.
        assert_eq!(unordered_format(&View::Unordered(0, 0, None)), None);
        assert_eq!(words(&null_uav_desc(None, None)), [R32_UINT, 4, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(words(&null_uav_buffer_desc(&View::Unordered(0, 0, None))), RAW_NULL);
        // A description that names no format, in every dimension.
        assert_eq!(words(&null_unordered(&unordered(0, 2))), [R32_UINT, 2, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(words(&null_unordered(&unordered(0, 3))), [R32_UINT, 3, 0, 0, 1, 0, 0, 0, 0]);
        assert_eq!(words(&null_unordered(&unordered(0, 4))), [R32_UINT, 4, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(words(&null_unordered(&unordered(0, 5))), [R32_UINT, 5, 0, 0, 1, 0, 0, 0, 0]);
        assert_eq!(words(&null_unordered(&unordered(0, 8))), [R32_UINT, 8, 0, 0, u32::MAX, 0, 0, 0, 0]);
        // A dimension that is none of a texture's: 2D.
        assert_eq!(words(&null_unordered(&unordered(0, 0))), [R32_UINT, 4, 0, 0, 0, 0, 0, 0, 0]);
        // Block-compressed (BC1, BC3, BC6H, BC7), video (NV12) and numbers
        // that are no format: no class, the unsigned null.
        for format in [71, 77, 95, 98, 103, 200, u32::MAX] {
            for dimension in [1, 2, 3, 4, 5, 8] {
                let desc = null_unordered(&unordered(format, dimension));
                assert_eq!(desc.Format, DXGI_FORMAT_R32_UINT, "format {format}, dimension {dimension}");
            }
        }
        // Raw and structured buffer views: raw, whatever is looked at.
        let raw = View::Unordered(0, 0, Some([39, 1, 0, 0, 64, 0, 0, 0, 1, 0]));
        let structured = View::Unordered(0, 0, Some([0, 1, 0, 0, 64, 16, 0, 0, 0, 0]));
        assert_eq!(words(&null_unordered(&raw)), RAW_NULL);
        assert_eq!(words(&null_unordered(&structured)), RAW_NULL);
    }

    /// No null description is in the title's own format: the host refuses a
    /// null view in a typeless, depth, sRGB or block-compressed format, or
    /// one it cannot store, and removes the device. Whatever number the
    /// title's description holds, in whatever dimension, the null is in
    /// R32_FLOAT or R32_UINT, or raw in R32_TYPELESS.
    #[test]
    fn a_null_unordered_view_is_in_no_format_the_host_refuses() {
        for format in (0..=300).chain([u32::MAX]) {
            for dimension in 0..=12 {
                let desc = null_unordered(&unordered(format, dimension));
                // (A buffer view that names no format is no typed one.)
                let raw = dimension == 1 && words(&desc) == RAW_NULL;
                assert!(
                    raw || matches!(desc.Format, DXGI_FORMAT_R32_FLOAT | DXGI_FORMAT_R32_UINT),
                    "format {format}, dimension {dimension}: {:?}",
                    desc.Format
                );
            }
            for (stride, flags) in [(0, 1), (16, 0), (16, 1)] {
                let view = View::Unordered(0, 0, Some([format, 1, 0, 0, 64, stride, 0, 0, flags, 0]));
                assert_eq!(words(&null_unordered(&view)), RAW_NULL, "format {format}");
            }
        }
    }

    /// GPU-based validation, #819: "UAV resource format channel class
    /// differs from that expected by shader: Component Type Expected:
    /// FLOAT/UNORM/SNORM, Component Type In Descriptor: UINT". Translated
    /// shaders store to float and normalized views through float handles;
    /// the null under one was R32_UINT, for a typed buffer view and for a
    /// texture view of any dimension.
    #[test]
    fn gbv_uav_channel_class_float_expected_uint_in_descriptor() {
        let class = |view: &View| channels(null_unordered(view).Format.0 as u32);
        // A typed buffer view (R32G32B32A32_FLOAT, R16G16B16A16_FLOAT,
        // R32_FLOAT), as the title's own null buffer view where a pass
        // binds nothing.
        for format in [2, 10, 41] {
            assert_eq!(class(&unordered(format, 1)), Some(Channels::Float), "format {format}");
        }
        // 2D targets a dispatch writes (R16G16B16A16_FLOAT, R11G11B10_FLOAT,
        // R8G8B8A8_UNORM, and B5G5R5A1_UNORM, which a host that cannot
        // store it leaves null), their arrays, and a 3D one (the wind
        // field).
        for format in [10, 26, 28, 86] {
            for dimension in [4, 5, 8] {
                assert_eq!(class(&unordered(format, dimension)), Some(Channels::Float), "format {format}");
            }
        }
        // A depth texture's unordered view is its colour twin's, of floats
        // (`twin_uav`): the null too.
        assert_eq!(class(&unordered(40, 4)), Some(Channels::Float));
    }

    /// GPU-based validation's other pair, "Component Type Expected: UINT,
    /// Component Type In Descriptor: SINT" (or FLOAT), is not made in its
    /// place: the integer handles of translated shaders (atomics, halves)
    /// are unsigned, and the null of an integer view, signed or not, stays
    /// unsigned.
    #[test]
    fn gbv_uav_channel_class_uint_expected_meets_an_unsigned_null() {
        // R32_UINT and R32G32_UINT (atomics), R16G16B16A16_UINT and R16_UINT
        // (halves), then the signed R32_SINT and R16G16B16A16_SINT.
        for format in [42, 17, 12, 57, 43, 14] {
            for dimension in [1, 2, 3, 4, 5, 8] {
                let desc = null_unordered(&unordered(format, dimension));
                assert_eq!(channels(desc.Format.0 as u32), Some(Channels::Unsigned), "format {format}");
            }
        }
    }

    /// GPU-based validation, #819: "SRV resource format channel class
    /// differs ... Component Type Expected: FLOAT/UNORM/SNORM, Component
    /// Type In Descriptor: UINT" names no null view. A null shader view is
    /// a texture view of normalized channels in the title's dimension, or a
    /// raw buffer view, whatever the title's format: none has integer
    /// channels.
    #[test]
    fn gbv_srv_channel_class_uint_in_descriptor_is_no_null_view() {
        let float = |desc: D3D12_SHADER_RESOURCE_VIEW_DESC| channels(desc.Format.0 as u32) == Some(Channels::Float);
        assert!(float(null_view_desc()));
        // R8G8B8A8_UNORM, R32_UINT, R16G16B16A16_SINT, R8_UINT, none, BC7.
        for format in [28, 42, 14, 62, 0, 98] {
            // Texture1D to a cube's array. (`srv_desc` promotes single cubes to
            // 1-cube arrays.)
            for dimension in 2..=10 {
                let desc = null_like_desc(&[format, dimension, 0, 0, 0, 0, 0, 0, 0, 0]).unwrap();
                assert!(float(desc), "format {format}, dimension {dimension}");
                let expected_dim = if dimension == D3D12_SRV_DIMENSION_TEXTURECUBE.0 as u32 {
                    D3D12_SRV_DIMENSION_TEXTURECUBEARRAY.0 as u32
                } else {
                    dimension
                };
                assert_eq!(desc.ViewDimension.0 as u32, expected_dim);
            }
            // No dimension, a buffer, a structure: the 2D null of `null_view`.
            for dimension in [0, 1, 11] {
                assert!(null_like_desc(&[format, dimension, 0, 0, 0, 0, 0, 0, 0, 0]).is_none());
            }
        }
        // (The buffer view is raw: validation takes it as of another
        // dimension than a typed handle's, not as of another class.)
        let buffer = null_buffer_view_desc();
        assert_eq!(buffer.Format, DXGI_FORMAT_R32_TYPELESS);
        // SAFETY: a buffer view's union member.
        assert_ne!(unsafe { buffer.Anonymous.Buffer }.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0, 0);
    }

    /// The host takes every null view the layer makes: with the debug layer
    /// on it says nothing of any, for every format number and dimension a
    /// title's description may hold, and the device stays.
    #[test]
    #[ignore = "requires D3D12 with the debug layer (Graphics Tools)"]
    fn the_host_takes_every_null_view_description() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::core::Interface;
        // Turning the debug layer on removes every device the process has
        // made already, the host's that the other hardware tests share among
        // them, and every later one then fails to make a device (0x887A0007).
        // So this runs in a process of its own.
        const CHILD: &str = "XIAOHU_TEST_DEBUG_LAYER_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let out =
                std::process::Command::new(std::env::current_exe().expect("this test binary"))
                    .args([
                        "--exact",
                        "descriptor::host::tests::the_host_takes_every_null_view_description",
                        "--ignored",
                        "--test-threads=1",
                    ])
                    .env(CHILD, "1")
                    .output()
                    .expect("the test binary started again");
            let said = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            // One test run: a name that matches none passes with 0.
            assert!(out.status.success() && said.contains("1 passed;"), "{said}");
            return;
        }
        // SAFETY: plain D3D12 calls on objects made here; slot 0 of the heap.
        unsafe {
            let mut debug: Option<ID3D12Debug> = None;
            D3D12GetDebugInterface(&mut debug).expect("the debug layer");
            debug.expect("the debug layer").EnableDebugLayer();
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).expect("a device");
            let device = device.expect("a device");
            let queue: ID3D12InfoQueue = device.cast().expect("the debug layer's messages");
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 1,
                    ..Default::default()
                })
                .expect("a view heap");
            let at = heap.GetCPUDescriptorHandleForHeapStart();
            let said = |what: std::fmt::Arguments| {
                let n = queue.GetNumStoredMessages();
                assert!(n == 0 && device.GetDeviceRemovedReason().is_ok(), "{what}: {n} messages");
            };
            queue.ClearStoredMessages();
            let shader = |desc: &D3D12_SHADER_RESOURCE_VIEW_DESC| {
                device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(desc), at)
            };
            shader(&null_view_desc());
            shader(&null_buffer_view_desc());
            said(format_args!("the null views of no description"));
            for format in (0..=300).chain([u32::MAX]) {
                for dimension in 0..=12 {
                    let desc = null_unordered(&unordered(format, dimension));
                    device.CreateUnorderedAccessView(None::<&ID3D12Resource>, None::<&ID3D12Resource>, Some(&desc), at);
                    said(format_args!("the null of an unordered view, format {format}, dimension {dimension}"));
                    if let Some(desc) = null_like_desc(&[format, dimension, 0, 0, 0, 0, 0, 0, 0, 0]) {
                        shader(&desc);
                        said(format_args!("the null of a shader view, format {format}, dimension {dimension}"));
                    }
                }
                for (stride, flags) in [(0, 1), (16, 0)] {
                    let view = View::Unordered(0, 0, Some([format, 1, 0, 0, 64, stride, 0, 0, flags, 0]));
                    let desc = null_unordered(&view);
                    device.CreateUnorderedAccessView(None::<&ID3D12Resource>, None::<&ID3D12Resource>, Some(&desc), at);
                    said(format_args!("the null of an untyped unordered buffer view, format {format}"));
                }
            }
        }
    }

    /// Typed buffer views of integer formats are marked in the table of
    /// strides; float, normalized, raw and structured ones are not, and the
    /// mark leaves the stride as it was.
    #[test]
    fn integer_typed_buffer_views_are_marked_in_the_table_of_strides() {
        use xiaohu_shader::emit::{VIEW_INTEGER, VIEW_SIGNED, VIEW_STRIDE_BITS};
        // Format, dimension (buffer), first element, count, stride, counter, flags.
        let uav = |format, stride, flags| View::Unordered(0, 0, Some([format, 1, 0, 0, 64, stride, 0, 0, flags, 0]));
        let srv = |format| View::Shader(0, Some([format, 1, 0x1688, 0, 0, 0, 64, 0, 0, 0]));
        assert_eq!(view_kind(&uav(12, 0, 0)), VIEW_INTEGER, "R16G16B16A16_UINT");
        assert_eq!(view_kind(&uav(57, 0, 0)), VIEW_INTEGER, "R16_UINT");
        assert_eq!(view_kind(&uav(59, 0, 0)), VIEW_INTEGER | VIEW_SIGNED, "R16_SINT");
        assert_eq!(view_kind(&uav(10, 0, 0)), 0, "R16G16B16A16_FLOAT");
        assert_eq!(view_kind(&uav(58, 0, 0)), 0, "R16_SNORM");
        assert_eq!(view_kind(&uav(39, 0, 1)), 0, "raw");
        assert_eq!(view_kind(&uav(0, 16, 0)), 0, "structured");
        assert_eq!(view_kind(&View::Constant(0, 256)), 0, "constant");
        assert_eq!(view_stride(&uav(12, 0, 0)), Some(8));
        assert_eq!(view_kind(&srv(12)), VIEW_INTEGER, "an SRV of R16G16B16A16_UINT");
        assert_eq!(view_stride(&srv(12)), Some(8));
        // What a shader reads of the stride.
        let word = view_stride(&uav(59, 0, 0)).unwrap_or(0) | view_kind(&uav(59, 0, 0));
        assert_eq!(word & VIEW_STRIDE_BITS, 2, "R16_SINT's stride under the marks");
        assert_eq!(VIEW_STRIDE_BITS & (VIEW_INTEGER | VIEW_SIGNED), 0);
    }

    /// Under `table_atomics` (Intel under Windows), `VIEW_ATOMIC_INT` marks ONLY
    /// single-channel 32-bit `R32_UINT` (42) and `R32_SINT` (43) typed buffer views,
    /// excluding multi-channel 4-byte integer formats (`R10G10B10A2_UINT`,
    /// `R8G8B8A8_{UINT,SINT}`, `R16G16_{UINT,SINT}`) that also have `VIEW_INTEGER | 4`.
    #[test]
    fn atomic_int_flag_marks_only_r32_uint_and_r32_sint() {
        use xiaohu_shader::emit::{
            VIEW_ATOMIC_INT, VIEW_INTEGER, VIEW_SIGNED, VIEW_STRIDE_BITS, VIEW_STRIDE_BITS_ATOMIC,
        };
        let uav = |format, stride, flags| View::Unordered(0, 0, Some([format, 1, 0, 0, 64, stride, 0, 0, flags, 0]));

        // Single-channel 32-bit integer formats: marked with VIEW_ATOMIC_INT when enabled.
        let (s42, k42) = view_stride_and_kind_with_atomic_flag(&uav(42, 0, 0), true).unwrap();
        assert_eq!(s42, 4);
        assert_eq!(k42, VIEW_INTEGER | VIEW_ATOMIC_INT);
        assert_eq!((s42 | k42) & VIEW_STRIDE_BITS_ATOMIC, 4);

        let (s43, k43) = view_stride_and_kind_with_atomic_flag(&uav(43, 0, 0), true).unwrap();
        assert_eq!(s43, 4);
        assert_eq!(k43, VIEW_INTEGER | VIEW_SIGNED | VIEW_ATOMIC_INT);
        assert_eq!((s43 | k43) & VIEW_STRIDE_BITS_ATOMIC, 4);

        // Multi-channel 4-byte integer formats: stride 4 + VIEW_INTEGER, NO VIEW_ATOMIC_INT.
        for (fmt, name) in [
            (25, "R10G10B10A2_UINT"),
            (30, "R8G8B8A8_UINT"),
            (32, "R8G8B8A8_SINT"),
            (36, "R16G16_UINT"),
            (38, "R16G16_SINT"),
        ] {
            let (s, k) = view_stride_and_kind_with_atomic_flag(&uav(fmt, 0, 0), true).unwrap();
            assert_eq!(s, 4, "{name} stride");
            assert_ne!(k & VIEW_INTEGER, 0, "{name} still keeps VIEW_INTEGER for d16");
            assert_eq!(k & VIEW_ATOMIC_INT, 0, "{name} must NOT set VIEW_ATOMIC_INT");
            assert_eq!(shift_for_stride_inner(8, s | k, true), 8, "{name} shift preserved");
        }

        // Disabled (NVIDIA/AMD/Wine): VIEW_ATOMIC_INT is never set so SLOT_STRIDES words are untouched.
        for fmt in [42, 43] {
            let (s, k) = view_stride_and_kind_with_atomic_flag(&uav(fmt, 0, 0), false).unwrap();
            assert_eq!(k & VIEW_ATOMIC_INT, 0);
            assert_eq!((s | k) & VIEW_STRIDE_BITS, 4);
            assert_eq!(shift_for_stride_inner(8, s | k, false), 8);
        }

        // With table_atomics enabled, R32_UINT / R32_SINT have shift 0.
        assert_eq!(shift_for_stride_inner(0, s42 | k42, true), 0);
        assert_eq!(shift_for_stride_inner(0, s43 | k43, true), 0);
        assert_eq!(VIEW_STRIDE_BITS_ATOMIC & (VIEW_INTEGER | VIEW_SIGNED | VIEW_ATOMIC_INT), 0);
    }

    #[test]
    fn copy_memo_defaults_off_and_honors_enable_values() {
        assert!(!parse_copy_memo(None));
        assert!(!parse_copy_memo(Some("")));
        assert!(!parse_copy_memo(Some("0")));
        assert!(!parse_copy_memo(Some("off")));
        assert!(!parse_copy_memo(Some("FALSE")));
        assert!(!parse_copy_memo(Some(" no ")));
        assert!(!parse_copy_memo(Some("invalid")));

        assert!(parse_copy_memo(Some("1")));
        assert!(parse_copy_memo(Some("on")));
        assert!(parse_copy_memo(Some("TRUE")));
        assert!(parse_copy_memo(Some(" yes ")));
    }

    #[test]
    fn copy_memo_weak_does_not_pin_strong_count_and_falls_back_after_eviction() {
        use std::sync::Arc;

        let mut memo: CopyMemo<u64> = CopyMemo::default();
        let owner = Arc::new(42u64);
        assert_eq!(Arc::strong_count(&owner), 1);

        let mut misses = 0u32;
        let mut hits = 0u32;

        // First lookup caches Weak<u64>; once the caller drops its Arc, strong_count stays 1.
        {
            let v1 = memo
                .get_or_insert_with(0x1000, 1, 10, 0xA000, 64, || 1, || 10, |_| hits += 1, |_, _| {
                    misses += 1;
                    Some(owner.clone())
                })
                .expect("cached entry");
            assert_eq!(*v1, 42);
            assert_eq!(Arc::strong_count(&owner), 2);
        }
        assert_eq!(Arc::strong_count(&owner), 1, "CopyMemo must not pin Arc strong_count above 1");
        assert_eq!((misses, hits), (1, 0));

        // Hit upgrades Weak<u64>, runs on_hit, and again leaves strong_count == 1 after drop.
        {
            let v2 = memo
                .get_or_insert_with(0x1000, 1, 10, 0xA000, 64, || 1, || 10, |_| hits += 1, |_, _| {
                    misses += 1;
                    Some(Arc::new(999))
                })
                .expect("cache hit");
            assert_eq!(*v2, 42);
            assert!(Arc::ptr_eq(&v2, &owner));
        }
        assert_eq!(Arc::strong_count(&owner), 1, "CopyMemo hit must leave Arc strong_count at 1");
        assert_eq!((misses, hits), (1, 1));

        // Evict the backing Arc (simulating shadow.rs reclaiming an idle window on another thread).
        drop(owner);

        // Lookup sees dead Weak, clears the stale slot, and falls back to fresh lookup.
        let replacement = Arc::new(99u64);
        {
            let v3 = memo
                .get_or_insert_with(0x1000, 1, 10, 0xA000, 64, || 1, || 10, |_| hits += 1, |_, _| {
                    misses += 1;
                    Some(replacement.clone())
                })
                .expect("fallback after eviction");
            assert_eq!(*v3, 99);
            assert!(Arc::ptr_eq(&v3, &replacement));
        }
        assert_eq!(Arc::strong_count(&replacement), 1);
        assert_eq!((misses, hits), (2, 1));
        assert_eq!(memo.filled, 1);

        // If replacement is evicted and lookup returns None, the dead slot stays cleared.
        drop(replacement);
        let gone = memo.get_or_insert_with(0x1000, 1, 10, 0xA000, 64, || 1, || 10, |_| hits += 1, |_, _| {
            misses += 1;
            None
        });
        assert!(gone.is_none());
        assert_eq!(memo.filled, 0);
        assert_eq!((misses, hits), (3, 1));
    }

    #[test]
    fn copy_memo_invalidates_on_list_seq_frame_clear_and_nested_scope() {
        use std::sync::Arc;

        let mut memo: CopyMemo<u64> = CopyMemo::default();
        let a = Arc::new(10u64);
        let b = Arc::new(20u64);
        let c = Arc::new(30u64);
        let d = Arc::new(40u64);
        let mut misses = 0u32;
        let mut hits = 0u32;

        let v1 = memo.get_or_insert_with(0x1000, 1, 10, 0xA000, 64, || 1, || 10, |_| hits += 1, |_, _| {
            misses += 1;
            Some(a.clone())
        });
        assert_eq!(v1.as_deref(), Some(&10));

        // None is never cached.
        let none = memo.get_or_insert_with(0x1000, 1, 10, 0xB000, 64, || 1, || 10, |_| hits += 1, |_, _| {
            misses += 1;
            None
        });
        assert!(none.is_none());

        // Stage seq change invalidates cache.
        let v2 = memo.get_or_insert_with(0x1000, 2, 10, 0xA000, 64, || 2, || 10, |_| hits += 1, |_, _| {
            misses += 1;
            Some(b.clone())
        });
        assert_eq!(v2.as_deref(), Some(&20));

        // Frame change invalidates cache.
        let v3 = memo.get_or_insert_with(0x1000, 2, 11, 0xA000, 64, || 2, || 11, |_| hits += 1, |_, _| {
            misses += 1;
            Some(c.clone())
        });
        assert_eq!(v3.as_deref(), Some(&30));

        // Switching list invalidates cache.
        let v4 = memo.get_or_insert_with(0x2000, 2, 11, 0xA000, 64, || 2, || 11, |_| hits += 1, |_, _| {
            misses += 1;
            Some(d.clone())
        });
        assert_eq!(v4.as_deref(), Some(&40));
        assert_eq!((misses, hits), (5, 0));

        // Targeted clear_for ignores other lists and clears the matching list.
        memo.clear_for(0x1000);
        assert_eq!(memo.filled, 1);
        memo.clear_for(0x2000);
        assert_eq!(memo.filled, 0);

        // Disabled memo_scope_with must not touch MEMO_LIST TLS.
        assert_eq!(MEMO_LIST.get(), 0);
        {
            let _off = memo_scope_with(0x9999, false);
            assert_eq!(MEMO_LIST.get(), 0);
        }
        assert_eq!(MEMO_LIST.get(), 0);

        // Nested enabled MemoScope restores previous list id on drop.
        {
            let _outer = memo_scope_with(0x1111, true);
            assert_eq!(MEMO_LIST.get(), 0x1111);
            {
                let _inner = memo_scope_with(0x2222, true);
                assert_eq!(MEMO_LIST.get(), 0x2222);
            }
            assert_eq!(MEMO_LIST.get(), 0x1111);
        }
        assert_eq!(MEMO_LIST.get(), 0);
    }

    #[test]
    fn copy_memo_rejects_stale_hit_after_concurrent_stage_change() {
        use std::sync::{
            Arc, Barrier, Mutex,
            atomic::{AtomicU64, Ordering},
        };

        // Sanity-check that live stage::changed() advances stage::seq() (SeqCst).
        let live_before = crate::descriptor::stage::seq();
        crate::descriptor::stage::changed(0xA000, 0xA040);
        assert!(crate::descriptor::stage::seq() > live_before);

        let seq = Arc::new(AtomicU64::new(1));
        let old_arc = Arc::new(100u64);
        let new_arc = Arc::new(200u64);
        // External holder simulates another command list keeping the old Shadow
        // alive so Weak::upgrade() succeeds despite the concurrent remap.
        let pinned_old = old_arc.clone();
        let mapping = Arc::new(Mutex::new(old_arc));

        let mut memo: CopyMemo<u64> = CopyMemo::default();
        let mut hits = 0u32;
        let mut misses = 0u32;

        // Prime the memo at seq == 1.
        {
            let s0 = seq.load(Ordering::SeqCst);
            let primed = memo
                .get_or_insert_with(
                    0x1000,
                    s0,
                    10,
                    0xA000,
                    64,
                    || seq.load(Ordering::SeqCst),
                    || 10,
                    |_| hits += 1,
                    |_, _| {
                        misses += 1;
                        Some(mapping.lock().unwrap().clone())
                    },
                )
                .expect("primed entry");
            assert!(Arc::ptr_eq(&primed, &pinned_old));
        }
        assert_eq!((misses, hits, memo.filled), (1, 0, 1));

        let sampled_seq = Arc::new(Barrier::new(2));
        let remapped = Arc::new(Barrier::new(2));

        std::thread::scope(|scope| {
            let seq_w = seq.clone();
            let map_w = mapping.clone();
            let new_w = new_arc.clone();
            let b_sampled = sampled_seq.clone();
            let b_remapped = remapped.clone();
            let writer = scope.spawn(move || {
                b_sampled.wait();
                {
                    let mut guard = map_w.lock().unwrap();
                    *guard = new_w;
                    seq_w.fetch_add(1, Ordering::SeqCst);
                }
                b_remapped.wait();
            });

            // Reader samples seq_before == 1 and pauses before hitting the memo.
            let seq_before = seq.load(Ordering::SeqCst);
            assert_eq!(seq_before, 1);
            sampled_seq.wait();
            remapped.wait();

            // Old Arc is still live (Weak::upgrade() succeeds), yet the post-hit
            // sequence check must detect seq == 2, discard the stale Arc, clear
            // the memo, and fall back to a fresh lookup returning new_arc.
            assert_eq!(Arc::strong_count(&pinned_old), 1);
            let got = memo
                .get_or_insert_with(
                    0x1000,
                    seq_before,
                    10,
                    0xA000,
                    64,
                    || seq.load(Ordering::SeqCst),
                    || 10,
                    |_| hits += 1,
                    |_, _| {
                        misses += 1;
                        Some(mapping.lock().unwrap().clone())
                    },
                )
                .expect("fallback lookup");
            assert!(Arc::ptr_eq(&got, &new_arc), "must return remapped shadow, not stale cached Arc");
            assert_eq!(*got, 200);
            assert_eq!(hits, 0, "stale hit must not run on_hit");
            assert_eq!(misses, 2, "stale hit must fall back to lookup");
            assert_eq!(memo.filled, 0, "stale cache must be cleared on sequence mismatch");
            assert_eq!(Arc::strong_count(&pinned_old), 1, "stale Arc must not remain referenced");

            writer.join().unwrap();
        });

        // Subsequent lookups at the new sequence populate cleanly and hit.
        let s_now = seq.load(Ordering::SeqCst);
        assert_eq!(s_now, 2);
        let fresh = memo
            .get_or_insert_with(
                0x1000,
                s_now,
                10,
                0xA000,
                64,
                || seq.load(Ordering::SeqCst),
                || 10,
                |_| hits += 1,
                |_, _| {
                    misses += 1;
                    Some(mapping.lock().unwrap().clone())
                },
            )
            .expect("populate at new seq");
        assert!(Arc::ptr_eq(&fresh, &new_arc));
        let cached = memo
            .get_or_insert_with(
                0x1000,
                s_now,
                10,
                0xA000,
                64,
                || seq.load(Ordering::SeqCst),
                || 10,
                |_| hits += 1,
                |_, _| {
                    misses += 1;
                    None
                },
            )
            .expect("hit at new seq");
        assert!(Arc::ptr_eq(&cached, &new_arc));
        assert_eq!((misses, hits, memo.filled), (3, 1, 1));
    }

    #[test]
    fn copy_memo_does_not_cache_stale_miss_after_concurrent_stage_change() {
        use std::sync::{
            Arc, Barrier, Mutex,
            atomic::{AtomicU64, Ordering},
        };

        let seq = Arc::new(AtomicU64::new(1));
        let old_arc = Arc::new(10u64);
        let new_arc = Arc::new(20u64);
        let pinned_old = old_arc.clone();
        let mapping = Arc::new(Mutex::new(old_arc));

        let mut memo: CopyMemo<u64> = CopyMemo::default();
        let mut hits = 0u32;
        let mut misses = 0u32;

        let entered_lookup = Arc::new(Barrier::new(2));
        let remapped = Arc::new(Barrier::new(2));

        std::thread::scope(|scope| {
            let seq_w = seq.clone();
            let map_w = mapping.clone();
            let new_w = new_arc.clone();
            let b_entered = entered_lookup.clone();
            let b_remapped = remapped.clone();
            let writer = scope.spawn(move || {
                b_entered.wait();
                {
                    let mut guard = map_w.lock().unwrap();
                    *guard = new_w;
                    seq_w.fetch_add(1, Ordering::SeqCst);
                }
                b_remapped.wait();
            });

            // Reader misses at seq == 1; writer advances seq to 2 while lookup runs.
            let seq_before = seq.load(Ordering::SeqCst);
            let got = memo
                .get_or_insert_with(
                    0x1000,
                    seq_before,
                    10,
                    0xA000,
                    64,
                    || seq.load(Ordering::SeqCst),
                    || 10,
                    |_| hits += 1,
                    |_, _| {
                        misses += 1;
                        let snapshot = mapping.lock().unwrap().clone();
                        entered_lookup.wait();
                        remapped.wait();
                        Some(snapshot)
                    },
                )
                .expect("in-flight lookup result");
            assert!(Arc::ptr_eq(&got, &pinned_old));
            assert_eq!(
                memo.filled, 0,
                "must not insert lookup result when stage sequence advanced mid-lookup"
            );

            writer.join().unwrap();
        });

        // Next lookup at seq == 2 must miss and return new_arc rather than stale old_arc.
        let s_now = seq.load(Ordering::SeqCst);
        assert_eq!(s_now, 2);
        let next = memo
            .get_or_insert_with(
                0x1000,
                s_now,
                10,
                0xA000,
                64,
                || seq.load(Ordering::SeqCst),
                || 10,
                |_| hits += 1,
                |_, _| {
                    misses += 1;
                    Some(mapping.lock().unwrap().clone())
                },
            )
            .expect("fresh lookup at seq 2");
        assert!(Arc::ptr_eq(&next, &new_arc));
        assert_eq!((misses, hits, memo.filled), (2, 0, 1));
    }

    /// A slot given back and taken again at once keeps what its new taker
    /// put there: the release takes the old resource before the slot reads
    /// free, never the new one after (one slot, two threads, many rounds).
    #[test]
    fn a_released_slot_taken_again_keeps_the_new_takers_resource() {
        use std::sync::{Arc, Barrier};
        const ROUNDS: usize = 20_000;
        let next = Arc::new(Mutex::new((0u32, vec![true])));
        let kept: Arc<Vec<Mutex<Option<usize>>>> = Arc::new(vec![Mutex::new(None)]);
        let barrier = Arc::new(Barrier::new(2));
        let releaser = {
            let (next, kept, barrier) = (Arc::clone(&next), Arc::clone(&kept), Arc::clone(&barrier));
            std::thread::spawn(move || {
                let mut retired = Vec::new();
                for round in 0..ROUNDS {
                    // The slot is taken and keeps this round's old resource.
                    *kept[0].lock().unwrap() = Some(2 * round);
                    next.lock().unwrap().1[0] = true;
                    barrier.wait();
                    let mut count = 0;
                    retired.extend(give_back(&next, &kept, 0, 1, 0, 1, |given| count = given));
                    assert_eq!(count, 1);
                    barrier.wait();
                    // The taker looks at the slot before the next round.
                    barrier.wait();
                }
                retired
            })
        };
        let mut lost = 0;
        for round in 0..ROUNDS {
            barrier.wait();
            // Take the slot as soon as it reads free, and keep a new resource.
            loop {
                let mut guard = next.lock().unwrap();
                if !guard.1[0] {
                    guard.1[0] = true;
                    break;
                }
                drop(guard);
                std::hint::spin_loop();
            }
            let old = kept[0].lock().unwrap().replace(2 * round + 1);
            assert_ne!(old, Some(2 * round + 1));
            barrier.wait();
            if *kept[0].lock().unwrap() != Some(2 * round + 1) {
                lost += 1;
            }
            barrier.wait();
        }
        let retired = releaser.join().unwrap();
        assert_eq!(lost, 0, "the new taker's resource was taken from it");
        assert!(retired.iter().all(|r| r % 2 == 0), "a new taker's resource was retired");
        // Every old resource went exactly once: by the release, or (when the
        // new taker came first, which the slot's lock orders) never kept.
        assert!(retired.len() <= ROUNDS);
    }

    /// Only slots that were taken are emptied and counted, and a range past
    /// the dynamic slots or one that overflows is cut where they end.
    #[test]
    fn give_back_counts_and_empties_only_taken_slots() {
        let next = Mutex::new((0u32, vec![true, false, true, true]));
        let kept: Vec<Mutex<Option<u32>>> = (0..6).map(|i| Mutex::new(Some(i))).collect();
        let mut count = 0;
        let old = give_back(&next, &kept, 2, 4, 0, 3, |given| count = given);
        assert_eq!((count, old), (2, vec![2, 4]));
        assert_eq!(*kept[3].lock().unwrap(), Some(3), "a free slot keeps what it had");
        assert_eq!(next.lock().unwrap().1, [false, false, false, true]);
        let old = give_back(&next, &kept, 2, 4, 3, u32::MAX, |given| count = given);
        assert_eq!((count, old), (1, vec![5]));
        let old = give_back(&next, &kept, 2, 4, 9, 1, |_| panic!("nothing to give back"));
        assert!(old.is_empty());
    }

    #[test]
    fn heap_pass_sources_count_first_notification_until_drain() {
        let mut pending = PendingBufferSlots { slots: BufferChanges::new(5, true), sources: [0; 5] };
        for (index, by) in [By::Write, By::Drain, By::Draw, By::HeapPass].into_iter().enumerate() {
            pending.insert(index as u32, Some(by), true);
            pending.insert(index as u32, None, true);
        }
        pending.insert(4, None, true);
        let drained = std::mem::replace(&mut pending, PendingBufferSlots { slots: BufferChanges::new(5, true), sources: [0; 5] });
        assert_eq!(drained.sources, [1; 5]);
        assert_eq!(drained.slots.len(), 5);
        pending.insert(0, None, true);
        assert_eq!(pending.sources, [0, 0, 0, 0, 1]);
        let mut off = PendingBufferSlots { slots: BufferChanges::new(5, true), sources: [0; 5] };
        off.insert(0, None, false);
        assert_eq!(off.sources, [0; 5]);
        assert_eq!(off.slots.drain(), pending.slots.drain());
    }

    #[test]
    fn note_buffer_change_policy_handles_draw_changes_and_heap_pass() {
        // Switch off: legacy behavior always marks buffer slots changed and
        // marks removals when present.
        assert!(note_buffer_should_change(false, By::HeapPass, 0, true, false));
        assert!(note_buffer_should_change(false, By::Draw, 0, true, false));
        assert!(note_buffer_should_change(false, By::HeapPass, 1, false, true));

        // Switch on, By::HeapPass: heap_buffers updates Picks immediately, so
        // it never re-queues the slot into changed (whether buffer or removed).
        assert!(!note_buffer_should_change(true, By::HeapPass, 0, true, false));
        assert!(!note_buffer_should_change(true, By::HeapPass, 0, true, true));
        assert!(!note_buffer_should_change(true, By::HeapPass, 42, true, false));
        assert!(!note_buffer_should_change(true, By::HeapPass, 42, false, true));

        // Switch on, By::Draw: deferred first materialization (prev_made == 0)
        // of an already-tracked slot skips re-noting, whereas a newly seen
        // buffer slot or a slot whose materialized view really changed
        // (prev_made != 0) or ceased to be a buffer MUST still be noted.
        assert!(!note_buffer_should_change(true, By::Draw, 0, true, false));
        assert!(note_buffer_should_change(true, By::Draw, 0, true, true));
        assert!(note_buffer_should_change(true, By::Draw, 99, true, false));
        assert!(note_buffer_should_change(true, By::Draw, 99, false, true));
        assert!(!note_buffer_should_change(true, By::Draw, 99, false, false));

        // Switch on, By::Write / By::Drain: always notes buffer writes and removals.
        assert!(note_buffer_should_change(true, By::Write, 0, true, false));
        assert!(note_buffer_should_change(true, By::Drain, 0, true, false));
        assert!(note_buffer_should_change(true, By::Write, 42, false, true));
        assert!(!note_buffer_should_change(true, By::Write, 42, false, false));
    }

    /// Only a sampler's records are taken for one in a heap of views.
    #[test]
    fn only_sampler_records_are_samplers_in_a_heap_of_views() {
        assert!(sampler_in_views(&View::Sampler([0; 13]), "test"));
        assert!(sampler_in_views(&View::ConsoleSampler([0; 27]), "test"));
        assert!(!sampler_in_views(&View::Constant(0, 256), "test"));
        assert!(!sampler_in_views(&View::Shader(0, None), "test"));
        assert!(!sampler_in_views(&View::Unordered(0, 0, None), "test"));
    }

    #[test]
    fn retired_remake_invalidates_made_on_null_or_deferred() {
        let valid_key = (1u64 << 32) | 7u64;
        assert_ne!(REMADE_AWAY, 0);
        assert_ne!(REMADE_AWAY, valid_key);
        // Deferred buffer view or null fallback clears `made` to 0 so
        // `can_skip_same_write` (`XIAOHU_FAST_VIEW_COPY`) will not skip later writes.
        assert_eq!(retired_remake_made_value(true, false, valid_key), 0);
        assert_eq!(retired_remake_made_value(true, true, valid_key), 0);
        assert_eq!(retired_remake_made_value(false, false, valid_key), 0);
        // Only a remade slot backed by a live replacement resource restores `key`.
        assert_eq!(retired_remake_made_value(false, true, valid_key), valid_key);
    }

    #[test]
    fn fed_bytes_decode_matches_srv_desc_and_element_size() {
        let mut resource = [0u32; 14];
        resource[0] = 1; // BUFFER
        resource[4] = 4096; // width lo
        resource[5] = 0; // width hi

        let cases: Vec<([u32; 10], u64)> = vec![
            // Raw R32_TYPELESS buffer
            ([DXGI_FORMAT_R32_TYPELESS.0 as u32, 1, 5768, 0, 16, 0, 256, 0, D3D12_BUFFER_SRV_FLAG_RAW.0 as u32, 0], 0x2_0000_0000),
            // Structured buffer (Format = UNKNOWN, stride = 64)
            ([DXGI_FORMAT_UNKNOWN.0 as u32, 1, 5768, 0, 4, 0, 32, 64, 0, 0], 0x3_0000_1000),
            // Typed buffer (must return Err(Typed))
            ([DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32, 1, 5768, 0, 0, 0, 64, 0, 0, 0], 0x4_0000_0000),
            // Raw with non-zero stride
            ([DXGI_FORMAT_R32_TYPELESS.0 as u32, 1, 5768, 0, 2, 0, 16, 16, D3D12_BUFFER_SRV_FLAG_RAW.0 as u32, 0], 0x5_0000_0000),
        ];

        for (words, base) in cases {
            let d = srv_desc(&words);
            let b = unsafe { d.Anonymous.Buffer };
            let raw = d.Format == DXGI_FORMAT_R32_TYPELESS && b.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0;
            let structured = d.Format == DXGI_FORMAT_UNKNOWN && b.StructureByteStride > 0;
            let old = if !raw && !structured {
                Err(NotFed::Typed)
            } else {
                let elem = element_size(&d);
                let read = base.checked_add(b.FirstElement.saturating_mul(elem)).unwrap_or(u64::MAX);
                let bytes = u64::from(b.NumElements) * elem;
                let width = u64::from(resource[4]) | u64::from(resource[5]) << 32;
                Ok((read, bytes, width))
            };
            let fast = fed_bytes_decode(&resource, &words, base);
            assert_eq!(fast.as_ref().ok(), old.as_ref().ok(), "Ok mismatch for words={words:?}");
            assert_eq!(
                matches!(fast, Err(NotFed::Typed)),
                matches!(old, Err(NotFed::Typed)),
                "Err(Typed) mismatch for words={words:?}"
            );
            let layout = fed_buffer_layout(&resource, &words);
            let expected_layout = old.ok().and_then(|(read, bytes, width)| {
                let len = u32::try_from(bytes).ok().filter(|&l| l > 0)?;
                Some((read, len, width.max(1)))
            });
            let actual_layout = layout.map(|(off, len, w)| (base.checked_add(off).unwrap_or(u64::MAX), len, w));
            assert_eq!(actual_layout, expected_layout, "fed_buffer_layout mismatch for words={words:?}");
        }
    }

    /// A sampler's record at a slot of a heap of views, through both ways a
    /// slot is made (`make_held`, a list's single slot; `make_from`, a title
    /// slot mirrored, by each of its callers): no sampler is made there and
    /// the slot gets a null view, which the debug layer says nothing of.
    /// (A `CreateSampler` at a view slot ends this process on an RX 9070 XT,
    /// debug layer on: the fault this guards against.) Run alone: the host is
    /// made with the debug layer on.
    #[test]
    #[ignore = "requires D3D12 with the debug layer (Graphics Tools); run alone"]
    fn a_sampler_record_in_a_heap_of_views_makes_no_sampler() {
        // SAFETY: set before the host is made, on the one test thread that uses it.
        unsafe { std::env::set_var("XIAOHU_D3D12_DEBUG", "1") };
        let host = host().expect("a D3D12 host");
        let heap = HostHeap::new(false, 64).expect("a host view heap");
        let _ = host.log_messages();
        for (index, view) in [(1, View::Sampler([0; 13])), (2, View::ConsoleSampler([0; 27]))] {
            assert!(heap.make_held(index, &view).is_none());
            assert_eq!(host.log_messages(), None, "make_held of {view:?}");
            let mut record = [0u32; 8];
            let handle = record.as_mut_ptr() as u64;
            assert!(super::super::write_record(handle, view.clone()));
            for by in [By::Write, By::Draw, By::Drain] {
                // (It gives the record's view, whatever the slot got.)
                let read = heap.make_from(index + 8, handle, by, Again::No);
                assert!(matches!(read, Some(View::Sampler(_) | View::ConsoleSampler(_))), "{read:?}");
                assert_eq!(host.log_messages(), None, "make_from by {by:?} of {view:?}");
            }
        }
        // SAFETY: the device made above.
        assert!(unsafe { host.device.GetDeviceRemovedReason() }.is_ok());
        // The control, last (the layer then removes the device): the layer
        // was on and reports a shader view of neither a resource nor a
        // description.
        // SAFETY: a valid slot of a live heap.
        unsafe { host.device.CreateShaderResourceView(None::<&ID3D12Resource>, None, heap.cpu(0)) };
        assert!(host.log_messages().is_some(), "the debug layer is not on: the test told nothing");
    }

    /// The title writes its samplers into a heap no shader sees and copies them: the slot is known
    /// only where the copy is mirrored, and there the log must name it.
    #[test]
    fn a_point_sampler_mirrored_into_a_slot_is_told_with_its_slot() {
        if host().is_none() {
            eprintln!("no host GPU; skipped");
            return;
        }
        let heap = HostHeap::new(true, 128).expect("a host sampler heap");
        let mut words = [0u32; 27];
        (words[1], words[2], words[3], words[13], words[16]) = (2, 2, 1, 1, 1);
        words[6..9].copy_from_slice(&[1, 1, 1]);
        words[10] = 12.0f32.to_bits();
        let mut record = [0u32; 8];
        let handle = record.as_mut_ptr() as u64;
        assert!(super::super::write_record(handle, View::ConsoleSampler(words)));
        // A slot no other test uses.
        const SLOT: u32 = 101;
        assert!(heap.make_from(SLOT, handle, By::Write, Again::No).is_some());
        assert!(!crate::sampler::note_point_slot(&words, SLOT), "the making told it");
        assert!(crate::sampler::note_point_slot(&words, SLOT + 1), "and no other slot");
    }

    #[test]
    fn null_fill_bounds_preserve_sampler_fallbacks_and_cap_block() {
        assert_eq!(null_fill_count(true, 128, 2048), 128);
        assert_eq!(null_fill_count(true, 0, 2048), 0);
        assert_eq!(null_fill_count(false, 1024, 131_072), 131_072);

        assert_eq!(null_fill_block_size(0), 0);
        assert_eq!(null_fill_block_size(128), 128);
        assert_eq!(null_fill_block_size(2048), 2048);
        assert_eq!(null_fill_block_size(1_000_000), 1 << 16);
    }

    /// Sampler heaps of fewer title slots than the host's size (the linear
    /// fallbacks after them), of exactly that size, and with no title slot,
    /// made with the debug layer on: the null fill of the title slots says
    /// nothing to the layer. Run alone: the host is made with the layer on.
    #[test]
    #[ignore = "requires D3D12 with the debug layer (Graphics Tools); run alone"]
    fn sampler_heaps_null_fill_their_title_slots_without_validation_messages() {
        // SAFETY: set before the host is made, on the one test thread that uses it.
        unsafe { std::env::set_var("XIAOHU_D3D12_DEBUG", "1") };
        let host = host().expect("a D3D12 host");
        let _ = host.log_messages();
        for count in [128, SAMPLERS, 0] {
            let heap = HostHeap::new(true, count).expect("a host sampler heap");
            assert_eq!(host.log_messages(), None, "sampler heap of {count} title slots");
            drop(heap);
        }
        // SAFETY: the device made above.
        assert!(unsafe { host.device.GetDeviceRemovedReason() }.is_ok());
    }

    #[test]
    fn formats_without_buffer_support_fail_the_host_check() {
        let Some(host) = host() else {
            eprintln!("no host GPU; skipped");
            return;
        };
        for format in [DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, DXGI_FORMAT_D32_FLOAT] {
            let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT {
                Format: format,
                ..Default::default()
            };
            // SAFETY: a plain query into our own structure.
            unsafe {
                host.device.CheckFeatureSupport(
                    D3D12_FEATURE_FORMAT_SUPPORT,
                    (&raw mut support).cast(),
                    size_of_val(&support) as u32,
                )
            }
            .unwrap();
            let supports_buffer = support.Support1.0 & D3D12_FORMAT_SUPPORT1_BUFFER.0 != 0;
            if format == DXGI_FORMAT_D32_FLOAT || !crate::host::on_wine() {
                assert!(!supports_buffer, "format {} unexpectedly supports buffers", format.0);
            }
            assert_eq!(
                buffer_view_ok(format, 0, 16, 0, false, 4096, false),
                supports_buffer,
                "buffer validation disagrees with host format support for format {}",
                format.0
            );
        }
    }

    #[test]
    fn a_srv_buffer_format_is_not_necessarily_a_uav_format() {
        let Some(host) = host() else {
            eprintln!("no host GPU; skipped");
            return;
        };
        let format = DXGI_FORMAT_R32G32B32_FLOAT;
        let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT {
            Format: format,
            ..Default::default()
        };
        // SAFETY: a plain query into our own structure.
        unsafe {
            host.device.CheckFeatureSupport(
                D3D12_FEATURE_FORMAT_SUPPORT,
                (&raw mut support).cast(),
                size_of_val(&support) as u32,
            )
        }
        .unwrap();
        assert_ne!(support.Support1.0 & D3D12_FORMAT_SUPPORT1_BUFFER.0, 0);
        let expected_uav =
            crate::host::on_wine() || support.Support1.0 & D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0 != 0;
        assert!(buffer_view_ok(format, 0, 16, 0, false, 4096, false));
        assert_eq!(buffer_view_ok(format, 0, 16, 0, false, 4096, true), expected_uav);
    }

    #[test]
    fn buffer_view_callers_validate_by_descriptor_type() {
        let Some(_) = host() else {
            eprintln!("no host GPU; skipped");
            return;
        };
        let format = DXGI_FORMAT_R32G32B32_FLOAT;
        let srv = D3D12_BUFFER_SRV { NumElements: 16, ..Default::default() };
        let uav = D3D12_BUFFER_UAV { NumElements: 16, ..Default::default() };
        assert!(buffer_srv_view_ok(format, &srv, 4096));
        assert_eq!(
            buffer_uav_view_ok(format, &uav, 4096),
            buffer_view_ok(format, 0, 16, 0, false, 4096, true),
        );
    }

    #[test]
    fn supported_typed_buffer_views_stay_available() {
        let Some(_) = host() else {
            eprintln!("no host GPU; skipped");
            return;
        };
        for format in [DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_UINT] {
            for uav in [false, true] {
                assert!(buffer_view_ok(format, 2, 16, 0, false, 4096, uav));
                assert!(!buffer_view_ok(format, 1020, 16, 0, false, 4096, uav));
                assert!(!buffer_view_ok(format, 0, 0, 0, false, 4096, uav));
            }
        }
        for uav in [false, true] {
            assert!(buffer_view_ok(DXGI_FORMAT_R32_TYPELESS, 0, 16, 0, true, 4096, uav));
            assert!(buffer_view_ok(DXGI_FORMAT_UNKNOWN, 0, 16, 16, false, 4096, uav));
        }
    }

    #[test]
    fn hot2a_bench_release_dynamic_batch_vs_single() {
        use std::hint::black_box;
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::time::Instant;

        let base = 1000u32;
        let dynamic = 1024u32;
        let next = Mutex::new((0u32, vec![false; dynamic as usize]));
        let free = AtomicU32::new(dynamic);
        let too_long = AtomicU32::new(u32::MAX);
        let kept: Vec<Mutex<Option<u64>>> = (0..(base + dynamic) as usize).map(|_| Mutex::new(None)).collect();
        let ranges: Vec<(u32, u32)> = (0..128u32).map(|i| (base + i * 2, 1)).collect();
        let iters = 1_000usize;

        let t_old = Instant::now();
        for _ in 0..iters {
            {
                let mut g = next.lock().unwrap();
                for &(first, _) in &ranges {
                    g.1[(first - base) as usize] = true;
                    *kept[first as usize].lock().unwrap() = Some(u64::from(first));
                }
            }
            let mut retired_n = 0usize;
            for &(first, n) in &ranges {
                let old = release_dynamic_range(&next, &free, &too_long, base, dynamic, &kept, first, n);
                retired_n += old.len();
            }
            assert_eq!(retired_n, ranges.len());
            black_box(retired_n);
        }
        let dt_old = t_old.elapsed();

        let t_new = Instant::now();
        for _ in 0..iters {
            {
                let mut g = next.lock().unwrap();
                for &(first, _) in &ranges {
                    g.1[(first - base) as usize] = true;
                    *kept[first as usize].lock().unwrap() = Some(u64::from(first));
                }
            }
            let old = release_dynamic_batch(&next, &free, &too_long, base, dynamic, &kept, ranges.iter().copied());
            assert_eq!(old.len(), ranges.len());
            black_box(old.len());
        }
        let dt_new = t_new.elapsed();
        assert_eq!(free.load(Ordering::Relaxed) >= dynamic, true);
        eprintln!(
            "BENCH_HOT2A release_dynamic_batch (128 ranges/list x {iters}): old={:.1} us/list new={:.1} us/list speedup={:.1}x",
            dt_old.as_nanos() as f64 / (iters as f64 * 1000.0),
            dt_new.as_nanos() as f64 / (iters as f64 * 1000.0),
            dt_old.as_secs_f64() / dt_new.as_secs_f64().max(1e-9),
        );
    }

    #[test]
    fn cpud_release_bitmap_heap_view_and_make_checks_and_benches() {
        use std::hint::black_box;
        use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
        use std::time::Instant;

        // 1. Verify HeapViewRange cache-line isolation.
        assert_eq!(std::mem::align_of::<HeapViewRange>(), 64);

        // 2. Equivalence of `give_back_bitmap` vs `give_back` and
        //    `release_dynamic_batch_bitmap` vs `release_dynamic_batch`
        //    across empty, sparse, dense, and duplicate ranges.
        let base = 1000u32;
        let dynamic = 512u32;
        for kept_pattern in [0usize, 2, 128] {
            let next_a = Mutex::new((0u32, vec![false; dynamic as usize]));
            let next_b = Mutex::new((0u32, vec![false; dynamic as usize]));
            let free_a = AtomicU32::new(dynamic);
            let free_b = AtomicU32::new(dynamic);
            let tl_a = AtomicU32::new(1);
            let tl_b = AtomicU32::new(1);
            let kept_a: Vec<Mutex<Option<u64>>> = (0..(base + dynamic) as usize).map(|_| Mutex::new(None)).collect();
            let kept_b: Vec<Mutex<Option<u64>>> = (0..(base + dynamic) as usize).map(|_| Mutex::new(None)).collect();
            let bits: Vec<AtomicU64> = (0..(dynamic as usize).div_ceil(64)).map(|_| AtomicU64::new(0)).collect();

            let mut ranges: Vec<(u32, u32)> = (0..128u32).map(|i| (base + i * 2, 1)).collect();
            // Include duplicate & out-of-bounds ranges to verify identical handling.
            ranges.push((base + 4, 1));
            ranges.push((10, 4));
            {
                let mut ga = next_a.lock().unwrap();
                let mut gb = next_b.lock().unwrap();
                for i in 0..128u32 {
                    let rel = (i * 2) as usize;
                    ga.1[rel] = true;
                    gb.1[rel] = true;
                    if (i as usize) < kept_pattern {
                        *kept_a[base as usize + rel].lock().unwrap() = Some(u64::from(base) + rel as u64);
                        *kept_b[base as usize + rel].lock().unwrap() = Some(u64::from(base) + rel as u64);
                        bits[rel >> 6].fetch_or(1u64 << (rel & 63), Ordering::Release);
                    }
                }
            }
            let mut old_a = release_dynamic_batch(&next_a, &free_a, &tl_a, base, dynamic, &kept_a, ranges.iter().copied());
            let mut old_b = release_dynamic_batch_bitmap(
                &next_b, &free_b, &tl_b, base, dynamic, &kept_b, &bits, ranges.iter().copied(),
            );
            old_a.sort_unstable();
            old_b.sort_unstable();
            assert_eq!(old_a, old_b, "pattern {kept_pattern} retired mismatch");
            assert_eq!(free_a.load(Ordering::Relaxed), free_b.load(Ordering::Relaxed));
            assert_eq!(next_a.lock().unwrap().1, next_b.lock().unwrap().1);
            assert!(bits.iter().all(|w| w.load(Ordering::Acquire) == 0));
        }

        // 3. Microbench: `release_dynamic_batch` vs `release_dynamic_batch_bitmap` (128 ranges, 2 kept).
        let next = Mutex::new((0u32, vec![false; dynamic as usize]));
        let free = AtomicU32::new(dynamic);
        let tl = AtomicU32::new(u32::MAX);
        let kept: Vec<Mutex<Option<u64>>> = (0..(base + dynamic) as usize).map(|_| Mutex::new(None)).collect();
        let bits: Vec<AtomicU64> = (0..(dynamic as usize).div_ceil(64)).map(|_| AtomicU64::new(0)).collect();
        let ranges: Vec<(u32, u32)> = (0..128u32).map(|i| (base + i * 2, 1)).collect();
        let iters = 2_000usize;

        let t_rel_old = Instant::now();
        for _ in 0..iters {
            {
                let mut g = next.lock().unwrap();
                for &(first, _) in &ranges {
                    g.1[(first - base) as usize] = true;
                }
                *kept[base as usize].lock().unwrap() = Some(1);
                *kept[base as usize + 2].lock().unwrap() = Some(2);
            }
            let out = release_dynamic_batch(&next, &free, &tl, base, dynamic, &kept, ranges.iter().copied());
            black_box(out.len());
        }
        let dt_rel_old = t_rel_old.elapsed();

        let t_rel_new = Instant::now();
        for _ in 0..iters {
            {
                let mut g = next.lock().unwrap();
                for &(first, _) in &ranges {
                    g.1[(first - base) as usize] = true;
                }
                *kept[base as usize].lock().unwrap() = Some(1);
                *kept[base as usize + 2].lock().unwrap() = Some(2);
                bits[0].store(0b101, Ordering::Release);
            }
            let out = release_dynamic_batch_bitmap(&next, &free, &tl, base, dynamic, &kept, &bits, ranges.iter().copied());
            black_box(out.len());
        }
        let dt_rel_new = t_rel_new.elapsed();
        eprintln!(
            "BENCH_CPUD release_dynamic_batch_bitmap (128 ranges, 2 kept x {iters}): old={:.2} us/list new={:.2} us/list speedup={:.2}x",
            dt_rel_old.as_nanos() as f64 / (iters as f64 * 1000.0),
            dt_rel_new.as_nanos() as f64 / (iters as f64 * 1000.0),
            dt_rel_old.as_secs_f64() / dt_rel_new.as_secs_f64().max(1e-9),
        );

        // 4. Microbench: inline `heap_view` fast path vs `#[inline(never)]` out-of-line.
        let hv = HeapViewRange([AtomicU64::new(0x1_0000_0000), AtomicU64::new(0x1_8000_0000)]);
        #[inline(never)]
        fn hv_out_of_line(hv: &HeapViewRange, address: u64, size: u32) -> Option<u32> {
            let end = hv.0[1].load(Ordering::Acquire);
            let start = hv.0[0].load(Ordering::Acquire);
            if end != 0 {
                return (address >= start && address + u64::from(size) <= end && (address - start).is_multiple_of(16))
                    .then(|| ((address - start) / 16) as u32);
            }
            None
        }
        #[inline(always)]
        fn hv_inline(hv: &HeapViewRange, address: u64, size: u32) -> Option<u32> {
            let end = hv.0[1].load(Ordering::Acquire);
            let start = hv.0[0].load(Ordering::Acquire);
            if end != 0 {
                let off = address.wrapping_sub(start);
                return (address >= start && address + u64::from(size) <= end && (off & 15) == 0)
                    .then(|| (off >> 4) as u32);
            }
            None
        }
        let hv_iters = 2_000_000usize;
        let t_hv_old = Instant::now();
        let mut hv_acc_old = 0u64;
        for i in 0..hv_iters {
            let addr = black_box(0x1_0000_0000u64 + ((i as u64 & 0xFFFF) << 4));
            if let Some(off) = hv_out_of_line(&hv, addr, 256) {
                hv_acc_old = hv_acc_old.wrapping_add(u64::from(off));
            }
        }
        let dt_hv_old = t_hv_old.elapsed();
        let t_hv_new = Instant::now();
        let mut hv_acc_new = 0u64;
        for i in 0..hv_iters {
            let addr = black_box(0x1_0000_0000u64 + ((i as u64 & 0xFFFF) << 4));
            if let Some(off) = hv_inline(&hv, addr, 256) {
                hv_acc_new = hv_acc_new.wrapping_add(u64::from(off));
            }
        }
        let dt_hv_new = t_hv_new.elapsed();
        assert_eq!(hv_acc_old, hv_acc_new);
        eprintln!(
            "BENCH_CPUD heap_view_inline ({hv_iters} calls): old_ool={:.2} ns/call new_inline={:.2} ns/call speedup={:.2}x",
            dt_hv_old.as_nanos() as f64 / hv_iters as f64,
            dt_hv_new.as_nanos() as f64 / hv_iters as f64,
            dt_hv_old.as_secs_f64() / dt_hv_new.as_secs_f64().max(1e-9),
        );

        // 5. Microbench: `buffer_slot_freed` lock-free `is_buffer` bitmap vs `BTreeSet` lock.
        let btree_set: Mutex<std::collections::BTreeSet<u32>> =
            Mutex::new((0..4096u32).map(|i| i * 3).collect());
        let is_buf_bits: Vec<AtomicU64> = (0..256).map(|_| AtomicU64::new(0)).collect();
        for i in 0..4096u32 {
            let idx = i * 3;
            is_buf_bits[(idx as usize) >> 6].fetch_or(1u64 << (idx & 63), Ordering::Release);
        }
        let freed_iters = 200_000usize;
        let t_fr_old = Instant::now();
        let mut fr_old = 0usize;
        for i in 0..freed_iters {
            // Non-buffer texture slot (index % 3 == 1).
            let idx = black_box(((i as u32) % 4096) * 3 + 1);
            if btree_set.lock().unwrap().contains(&idx) {
                fr_old += 1;
            }
        }
        let dt_fr_old = t_fr_old.elapsed();
        let t_fr_new = Instant::now();
        let mut fr_new = 0usize;
        for i in 0..freed_iters {
            let idx = black_box(((i as u32) % 4096) * 3 + 1);
            let w = (idx as usize) >> 6;
            let bit = 1u64 << (idx & 63);
            if is_buf_bits[w].load(Ordering::Acquire) & bit != 0 && btree_set.lock().unwrap().contains(&idx) {
                fr_new += 1;
            }
        }
        let dt_fr_new = t_fr_new.elapsed();
        assert_eq!(fr_old, fr_new);
        eprintln!(
            "BENCH_CPUD buffer_slot_freed_nonbuf ({freed_iters} calls): old_btree={:.2} ns/call new_bitmap={:.2} ns/call speedup={:.2}x",
            dt_fr_old.as_nanos() as f64 / freed_iters as f64,
            dt_fr_new.as_nanos() as f64 / freed_iters as f64,
            dt_fr_old.as_secs_f64() / dt_fr_new.as_secs_f64().max(1e-9),
        );

        // 6. Microbench: lock-free `made[index]` check vs `made_locks` stripe mutex lock (unchanged slot).
        let made_locks: Vec<MadeStripe> = (0..64).map(|_| MadeStripe(Mutex::default())).collect();
        let made_keys: Vec<AtomicU64> = (0..4096u64).map(|i| AtomicU64::new(0x1_0000_0000 | (i + 1))).collect();
        let m_iters = 400_000usize;
        let t_m_old = Instant::now();
        let mut m_old = 0u64;
        for i in 0..m_iters {
            let idx = black_box(i & 4095);
            let key = 0x1_0000_0000u64 | (idx as u64 + 1);
            let _g = made_locks[idx & 63].0.lock().unwrap();
            if made_keys[idx].load(Ordering::Relaxed) == key {
                m_old = m_old.wrapping_add(1);
            }
        }
        let dt_m_old = t_m_old.elapsed();
        let t_m_new = Instant::now();
        let mut m_new = 0u64;
        for i in 0..m_iters {
            let idx = black_box(i & 4095);
            let key = 0x1_0000_0000u64 | (idx as u64 + 1);
            if made_keys[idx].load(Ordering::Acquire) == key {
                m_new = m_new.wrapping_add(1);
            }
        }
        let dt_m_new = t_m_new.elapsed();
        assert_eq!(m_old, m_new);
        eprintln!(
            "BENCH_CPUD make_from_inner_unchanged ({m_iters} calls): old_locked={:.2} ns/call new_lockfree={:.2} ns/call speedup={:.2}x",
            dt_m_old.as_nanos() as f64 / m_iters as f64,
            dt_m_new.as_nanos() as f64 / m_iters as f64,
            dt_m_old.as_secs_f64() / dt_m_new.as_secs_f64().max(1e-9),
        );

        // 7. Equivalence of fast placed-buffer SRV/UAV decode vs `buffer_range`.
        let mut res = [0u32; 14];
        res[0] = 1;
        res[4] = 65536;
        let mut desc = [0u32; 16];
        desc[0] = 39; // R32_TYPELESS
        desc[1] = 1;  // BUFFER
        desc[2] = 5768;
        desc[4] = 16; // FirstElement
        desc[6] = 1024; // NumElements
        desc[8] = 1; // RAW
        desc[10] = 0x0010_0000;
        desc[11] = 0x0000_0001;
        let view_srv = View::Placed(false, res, desc);
        let expected_range = buffer_range(&view_srv);
        let host_desc = srv_desc(desc[..10].try_into().unwrap());
        let elem = element_size(&host_desc);
        let b = unsafe { host_desc.Anonymous.Buffer };
        let base = u64::from(desc[10]) | u64::from(desc[11]) << 32;
        assert_eq!(expected_range, Some((base + b.FirstElement * elem, u64::from(b.NumElements) * elem)));
        // Verify arithmetic-first 4 GiB check matches `exceeds_element_srv_limit`.
        for (first, count, elem) in [(0u64, 1024u32, 4u64), (100, 0, 16), (0x3FFF_FFE0, 16, 4), (0x4000_0000, 16, 4)] {
            let fast_no = elem == 0 || first.saturating_add(u64::from(count)).saturating_mul(elem) <= ELEMENT_SRV_LIMIT;
            if fast_no {
                assert!(!exceeds_element_srv_limit(first, count, elem, false, false));
                assert!(!exceeds_element_srv_limit(first, count, elem, true, false));
            }
        }
    }

    #[test]
    fn shifts_keeps_backing_buffer_alive_after_heap_handle_drops() {
        use std::rc::Rc;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct Backing {
            dropped: Arc<AtomicBool>,
            _mem: Box<[u32]>,
        }
        impl Drop for Backing {
            fn drop(&mut self) {
                self.dropped.store(true, Ordering::SeqCst);
            }
        }

        let dropped = Arc::new(AtomicBool::new(false));
        let mut mem = vec![0u32; xiaohu_shader::emit::SLOT_STRIDES_COUNT as usize].into_boxed_slice();
        let ptr = mem.as_mut_ptr();
        let backing = Backing { dropped: dropped.clone(), _mem: mem };

        let heap_side = Rc::new(Shifts::new(backing, ptr));
        // Simulates `stage::REGION` cloning its shared `Shifts` handle from `HostHeap::new`.
        let stage_side = Rc::clone(&heap_side);

        // Dropping the `HostHeap`-side owner must NOT drop the backing buffer
        // while `stage::REGION` still holds its clone.
        drop(heap_side);
        assert!(!dropped.load(Ordering::SeqCst));

        // Writes through the surviving clone land in the still-live buffer,
        // skip unchanged shifts, and ignore out-of-bounds indices.
        write_shift(Some(&stage_side), 7, 12);
        // SAFETY: `stage_side` still owns `backing._mem` (`ptr` is live).
        assert_eq!(unsafe { ptr.add(7).read_volatile() }, 12);

        // Unchanged shift (12) skips the write (verified by overwriting the
        // backing slot with a sentinel and observing `write_shift` leaves it).
        // SAFETY: `ptr` is live and exclusively accessed by this test.
        unsafe { ptr.add(7).write_volatile(0xDEAD_BEEF) };
        write_shift(Some(&stage_side), 7, 12);
        assert_eq!(unsafe { ptr.add(7).read_volatile() }, 0xDEAD_BEEF);

        // Changing back to 4 updates the backing slot.
        write_shift(Some(&stage_side), 7, 4);
        assert_eq!(unsafe { ptr.add(7).read_volatile() }, 4);

        // Out-of-bounds index is a no-op.
        write_shift(Some(&stage_side), xiaohu_shader::emit::SLOT_STRIDES_COUNT, 8);

        // Only dropping the final handle releases the backing buffer.
        drop(stage_side);
        assert!(dropped.load(Ordering::SeqCst));
    }

    #[test]
    fn strides_keeps_backing_buffer_alive_for_stage_writes_after_heap_drops() {
        use std::cell::UnsafeCell;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct Backing {
            drops: Arc<AtomicUsize>,
            word: Box<UnsafeCell<u32>>,
        }
        impl Drop for Backing {
            fn drop(&mut self) {
                self.drops.fetch_add(1, Ordering::SeqCst);
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        let backing = Backing { drops: drops.clone(), word: Box::new(UnsafeCell::new(0)) };
        let card = backing.word.get();
        let heap = Arc::new(Strides::with_held(backing, card, 1));
        let stage = Arc::clone(&heap);
        drop(heap);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        stage.write(0, 4);
        // SAFETY: `stage` owns the backing of this single mapped test word;
        // no other thread or reader accesses it during the write.
        assert_eq!(unsafe { stage.buffer.word.get().read_volatile() }, 4);
        drop(stage);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    /// A buffer view slot the title frees while `crate::slotfree` holds it
    /// back from the pool keeps its host slot, its stride and its place
    /// among the buffer slots, whatever makes it, until the hold ends; then
    /// the next look at it finds it changed and makes it null. A slot freed
    /// with no hold (the detour not placed) is a change at once, and a
    /// buffer slot nobody freed is left alone.
    #[test]
    fn a_held_freed_buffer_slot_keeps_its_view_until_it_returns() {
        if host().is_none() {
            eprintln!("no host GPU; skipped");
            return;
        }
        let heap = HostHeap::new(false, 64).expect("a host view heap");
        let stride = |index: u32| {
            let (_, data) = heap.strides.as_ref().expect("a view heap has a table of strides");
            // SAFETY: inside the table's mapping, which the heap owns.
            unsafe { data.card.add(index as usize).read_volatile() }
        };
        let listed = |index: u32| {
            heap.is_buffer_bit(index)
                && (crate::perf_flags::heap_pass_slot_bitmap()
                    || heap.buffers.lock().unwrap_or_else(|e| e.into_inner()).slots.contains(&index))
        };
        let made = |index: u32| heap.made[index as usize].load(std::sync::atomic::Ordering::Relaxed);
        // A typed unordered buffer view of R32_FLOAT (format 41, buffer
        // dimension): 4 bytes an element, by the format.
        let view = View::Unordered(0, 0, Some([41, 1, 0, 0, 64, 0, 0, 0, 0, 0]));
        // Slot 5 is freed and held, 9 freed with no hold, 7 never freed.
        let (held, unheld, kept) = (5u32, 9u32, 7u32);
        let mut records = [[0u32; 8]; 3];
        let handles: Vec<u64> = records.iter_mut().map(|r| r.as_mut_ptr() as u64).collect();
        for (&index, &handle) in [held, unheld, kept].iter().zip(&handles) {
            assert!(super::super::write_record(handle, view.clone()));
            assert!(heap.make_from(index, handle, By::Draw, Again::No).is_some());
            assert_ne!(made(index), 0, "slot {index} host descriptor made");
            assert_eq!(stride(index), 4, "slot {index} made");
            assert!(listed(index), "slot {index} made");
        }
        let (held_made, kept_made) = (made(held), made(kept));
        let _ = heap.buffer_changes();

        // The title's free, as the detour of its pool's free tells it: told
        // the slot goes, the record's tag cleared, told it went.
        let free = |index: u32, handle: u64, hold: bool| {
            if hold {
                heap.buffer_slot_freeing(index);
            }
            // SAFETY: the record's first word, the tag, of a live array.
            unsafe { (handle as *mut u32).write_volatile(0) };
            heap.buffer_slot_freed(index);
        };
        free(held, handles[0], true);
        free(unheld, handles[1], false);
        let (changes, _) = heap.buffer_changes();
        assert!(!changes.contains(&held), "a held slot is no change while held: {changes:?}");
        assert!(changes.contains(&unheld), "a slot freed with no hold is a change: {changes:?}");
        assert!(!changes.contains(&kept), "{changes:?}");
        assert!(heap.buffer_slot_held(held));
        assert!(!heap.buffer_slot_held(unheld) && !heap.buffer_slot_held(kept));
        let epoch_while_held = heap.shift_epoch();

        // Held: no making lets go of the host descriptor, stride or buffer membership.
        for (by, again) in [(By::Draw, Again::No), (By::Drain, Again::No), (By::Drain, Again::Yes), (By::Write, Again::Yes)] {
            assert!(heap.make_from(held, handles[0], by, again).is_none());
            assert_eq!(made(held), held_made, "held host descriptor nulled by {by:?}");
            assert_eq!(stride(held), 4, "held slot made by {by:?}");
            assert!(listed(held), "held slot made by {by:?}");
        }
        assert_eq!(heap.shift_epoch(), epoch_while_held, "shift_epoch unchanged while held");
        // The control: the same making of the slot freed with no hold makes it null.
        assert!(heap.make_from(unheld, handles[1], By::Draw, Again::No).is_none());
        assert_eq!(made(unheld), 0, "unheld host descriptor must be nulled");
        assert_eq!(stride(unheld), 0);
        assert!(!listed(unheld));
        assert_eq!(made(kept), kept_made);
        assert_eq!(stride(kept), 4);
        assert!(listed(kept));

        // The hold ends: a change, shift_epoch advances, and the next making makes the slot null.
        let epoch_before_return = heap.shift_epoch();
        heap.buffer_slot_returning(held);
        assert!(!heap.buffer_slot_held(held));
        assert!(heap.shift_epoch() > epoch_before_return, "shift_epoch must advance when a held buffer slot returns");
        let (changes, _) = heap.buffer_changes();
        assert!(changes.contains(&held), "a slot whose hold ended is a change: {changes:?}");
        assert!(!changes.contains(&kept), "{changes:?}");
        assert!(heap.make_from(held, handles[0], By::Drain, Again::No).is_none());
        assert_eq!(made(held), 0, "returned host descriptor must be nulled");
        assert_eq!(stride(held), 0);
        assert!(!listed(held));
        assert_eq!(made(kept), kept_made);
        assert_eq!(stride(kept), 4);
        assert!(listed(kept));
    }

    /// Slots of a view heap that show textures of mip handles, as the title's
    /// streaming writes them. The registry and the holds are the run's, so the
    /// tests that use them take turns.
    struct Streamed {
        heap: Box<HostHeap>,
        /// The records' memory, 32 bytes a slot, and its address.
        _records: Vec<u128>,
        start: u64,
        handles: Vec<u64>,
        _holds: std::sync::MutexGuard<'static, ()>,
        _retire: std::sync::MutexGuard<'static, ()>,
    }

    const STREAMED_SLOTS: u32 = 8;

    impl Streamed {
        /// `None`, said, without a host GPU, and where a slot waits for the age
        /// of its view too (under Wine), which these tests do not arrange.
        fn new() -> Option<Self> {
            if host().is_none() || crate::texevents::view_age() {
                eprintln!("no host GPU, or view ages are held; skipped");
                return None;
            }
            let retire = crate::host::test_retirement_lock();
            let holds = crate::texevents::HOLDS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let mut records = vec![0u128; 2 * STREAMED_SLOTS as usize];
            Some(Self {
                heap: Box::new(HostHeap::new(false, 64).expect("a host view heap")),
                start: records.as_mut_ptr() as u64,
                _records: records,
                handles: Vec::new(),
                _holds: holds,
                _retire: retire,
            })
        }

        fn slot(&self, index: u32) -> u64 {
            self.start + u64::from(index) * 32
        }

        /// A handle that shows `hosted`.
        fn handle(&mut self, hosted: &Arc<Hosted>) -> u64 {
            use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
            // Of a generation no other test uses.
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let handle = crate::mips::HANDLE | 0xfff0 << 24 | NEXT.fetch_add(1, Relaxed);
            shows(handle, hosted);
            self.handles.push(handle);
            handle
        }

        /// Writes the record of `view` at slot `index`, as an event does
        /// (`super::super::event_record`) if it is the slot's `own`, else as a
        /// copy of another slot's. Its key.
        fn write(&self, index: u32, view: View, own: bool) -> u64 {
            let [i, generation] = super::super::words_for(view);
            let key = u64::from(generation) << 32 | u64::from(i);
            if own {
                crate::texevents::slot_writing(self.slot(index), key);
            }
            super::super::write_words(self.slot(index), i, generation, Some([0; 5]));
            key
        }

        /// A making of the slot; false if it was left.
        fn make(&self, index: u32, by: By) -> bool {
            self.heap.make_from(index, self.slot(index), by, Again::No).is_some()
        }

        /// What a making changes: the record the slot is made from, the
        /// resource it shows, and whether it is held, and due.
        fn state(&self, index: u32) -> (u64, usize, Option<bool>) {
            (
                self.heap.made[index as usize].load(std::sync::atomic::Ordering::Relaxed),
                self.heap.kept_by(index).map_or(0, |kept| raw(&kept)),
                crate::texevents::test_hold(self.slot(index)),
            )
        }
    }

    impl Drop for Streamed {
        fn drop(&mut self) {
            for index in 0..STREAMED_SLOTS {
                crate::texevents::test_forget(self.slot(index));
            }
            for &handle in &self.handles {
                crate::texevents::handle_released(handle);
            }
        }
    }

    use crate::texevents::Hosted;
    use std::sync::Arc;

    /// 2D, 256x256, one slice, one level, RGBA8.
    const STREAMED_KEY: [u32; 14] = [3, 0, 0, 0, 256, 0, 256, 0x1_0001, 28, 1, 0, 0, 0, 0];

    fn raw(resource: &ID3D12Resource) -> usize {
        windows::core::Interface::as_raw(resource) as usize
    }

    fn shows(handle: u64, hosted: &Arc<Hosted>) {
        let shape = crate::texevents::handle_shape(&STREAMED_KEY, 0).expect("a plain texture has a layout");
        crate::texevents::handle_shows(handle, STREAMED_KEY, 0, shape, hosted.clone(), None);
    }

    /// The whole-level view of the handle's texture.
    fn streamed_view(handle: u64) -> View {
        let mut desc = [0; 16];
        desc[..8].copy_from_slice(&[28, 4, 0x1688, 0, 0, 1, 0, 0]);
        (desc[10], desc[11]) = (handle as u32, (handle >> 32) as u32);
        View::Placed(false, STREAMED_KEY, desc)
    }

    /// A texture of [`STREAMED_KEY`] on the card.
    fn streamed_texture() -> ID3D12Resource {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain object creation from live descriptions.
        unsafe {
            host().expect("asked before").device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut made,
            )
        }
        .expect("a texture on the card");
        made.expect("a texture on the card")
    }

    /// A made texture of the registry, its copy sent and run if `copied`, else
    /// not sent yet; and its resource.
    fn streamed(copied: bool) -> (Arc<Hosted>, usize) {
        let texture = streamed_texture();
        let at = raw(&texture);
        let hosted = Hosted::with_test_texture(texture, 1 << 18);
        if copied {
            hosted.set_sent(1);
        }
        (hosted, at)
    }

    /// Ahead of the drain a slot whose texture is not copied is left with its
    /// hold as they are, held or not; copied, it is made, its hold ends, and
    /// the drain finds it made.
    #[test]
    fn ahead_makes_a_slot_once_its_texture_is_copied_and_the_drain_finds_it_made() {
        let Some(mut s) = Streamed::new() else { return };
        let (hosted, at) = streamed(false);
        let handle = s.handle(&hosted);
        let key = s.write(0, streamed_view(handle), true);
        assert!(!s.make(0, By::Ahead));
        assert_eq!(s.state(0), (0, 0, None), "no hold is begun");
        // The control: the drain's making of the same record begins one.
        assert!(s.make(0, By::Drain));
        assert_eq!(s.state(0), (0, 0, Some(false)));
        assert!(!s.make(0, By::Ahead));
        assert_eq!(s.state(0), (0, 0, Some(false)), "the hold stands");

        hosted.set_sent(1);
        assert!(s.make(0, By::Ahead));
        assert_eq!(s.state(0), (key, at, None));
        assert!(!s.make(0, By::Ahead), "made already");
        // The drain: not due, and its making of the written slot changes
        // nothing.
        assert!(crate::texevents::due().is_empty());
        assert!(s.make(0, By::Drain));
        assert_eq!(s.state(0), (key, at, None));
    }

    /// The worker comes to a slot written again since it was handed over: the
    /// slot shows what its record names now, and a record the worker may not
    /// judge leaves it as it was: a title texture's, whose object the title can
    /// release meanwhile (there is none at this address), and one that is not
    /// the slot's own.
    #[test]
    fn ahead_makes_the_newest_record_and_none_of_a_title_texture() {
        let Some(mut s) = Streamed::new() else { return };
        let ((first, first_at), (second, second_at)) = (streamed(true), streamed(true));
        let (first, second) = (s.handle(&first), s.handle(&second));
        s.write(0, streamed_view(first), true);
        let key = s.write(0, streamed_view(second), true);
        assert!(s.make(0, By::Ahead));
        assert_eq!(s.state(0), (key, second_at, None));

        s.write(0, View::Shader(0x10, None), false);
        assert!(!s.make(0, By::Ahead));
        assert_eq!(s.state(0), (key, second_at, None), "a title texture's record");

        let key = s.write(1, streamed_view(first), false);
        assert!(!s.make(1, By::Ahead));
        assert_eq!(s.state(1), (0, 0, None), "a copied record");
        // The control: the drain makes the copied record's slot.
        assert!(s.make(1, By::Drain));
        assert_eq!(s.state(1), (key, first_at, None));
    }

    /// A newer texture of the handle waits for the drain that sends it: the
    /// slot is left to that drain, and made of the newer one after it.
    #[test]
    fn ahead_leaves_a_slot_whose_handle_has_a_newer_texture_waiting() {
        let Some(mut s) = Streamed::new() else { return };
        let ((old, _), (new, new_at)) = (streamed(true), streamed(false));
        let handle = s.handle(&old);
        let key = s.write(0, streamed_view(handle), true);
        shows(handle, &new);
        assert!(!s.make(0, By::Ahead));
        assert_eq!(s.state(0), (0, 0, None));
        new.set_sent(1);
        crate::texevents::handle_sent_batch(&[(handle, &new)]);
        assert!(s.make(0, By::Ahead));
        assert_eq!(s.state(0), (key, new_at, None));
    }

    /// A slot the title freed keeps what it showed for the lists that run: the
    /// worker ends no such hold, whether its record names no view or one the
    /// title wrote there since.
    #[test]
    fn ahead_leaves_a_freed_slot_as_it_is() {
        let Some(mut s) = Streamed::new() else { return };
        let ((old, old_at), (new, new_at)) = (streamed(true), streamed(true));
        let (old, new) = (s.handle(&old), s.handle(&new));
        let key = s.write(0, streamed_view(old), true);
        assert!(s.make(0, By::Ahead));
        crate::texevents::slot_freed(s.slot(0));
        // SAFETY: the record's first word, the tag, of a live array.
        unsafe { (s.slot(0) as *mut u32).write_volatile(0) };
        assert!(!s.make(0, By::Ahead));
        assert_eq!(s.state(0), (key, old_at, None));
        assert!(crate::texevents::test_freed(s.slot(0)));

        let written = s.write(0, streamed_view(new), true);
        assert!(!s.make(0, By::Ahead));
        assert_eq!(s.state(0), (key, old_at, None));
        assert!(crate::texevents::test_freed(s.slot(0)), "the hold is the drain's to end");
        // The control.
        assert!(s.make(0, By::Drain));
        assert_eq!(s.state(0), (written, new_at, None));
        assert!(!crate::texevents::test_freed(s.slot(0)));
    }

    /// The title frees a slot while a making of it is under way, which has read
    /// the slot's record: the free waits for it. The slot then shows what that
    /// making put there until it goes back to the pool, and no later making
    /// finds a view in it.
    #[test]
    fn a_free_waits_for_a_making_under_way_and_no_making_undoes_it() {
        let Some(mut s) = Streamed::new() else { return };
        let (hosted, at) = streamed(true);
        let handle = s.handle(&hosted);
        let key = s.write(0, streamed_view(handle), true);
        assert!(s.make(0, By::Drain));
        assert_eq!(s.state(0), (key, at, None));
        // Written again, for a making to come: the record names another view.
        let (next, next_at) = streamed(true);
        let next = s.handle(&next);
        let key = s.write(0, streamed_view(next), true);
        let (heap, slot) = (&*s.heap, s.slot(0));
        let tag = || super::super::read_record::<3>(slot)[0];
        std::thread::scope(|threads| {
            let making = heap.lock_stripe(0);
            let free = threads.spawn(move || super::super::free_apart(heap, 0, slot, true));
            std::thread::sleep(std::time::Duration::from_millis(50));
            assert!(!free.is_finished(), "the slot is being made");
            assert!(tag() == VIEW_TAG && !crate::texevents::test_freed(slot));
            drop(making);
            free.join().unwrap();
        });
        assert_eq!(tag(), 0);
        assert!(crate::texevents::test_freed(slot));
        // The drain that was to make the written view, and a draw.
        for by in [By::Drain, By::Draw, By::Ahead] {
            assert!(!s.make(0, by), "{by:?}");
            assert_eq!(s.state(0).1, at, "{by:?}: the lists in flight read it still");
            assert!(crate::texevents::test_freed(slot), "{by:?}");
        }
        assert_ne!(s.state(0).0, key);
        // The control: with the hold taken before the record ends, as it was, a
        // drain in between puts the written view in the slot.
        drop(crate::texevents::take_freed_hold(slot));
        let key = s.write(0, streamed_view(next), true);
        assert!(s.make(0, By::Drain));
        let again = s.handle(&hosted);
        let late = s.write(0, streamed_view(again), true);
        crate::texevents::slot_freed(slot);
        assert_eq!(s.state(0), (key, next_at, None));
        assert!(s.make(0, By::Drain));
        assert_eq!(s.state(0), (late, at, None));
        assert!(!crate::texevents::test_freed(slot));
    }

    /// A placed view of a title buffer.
    fn streamed_buffer_view() -> View {
        let mut resource = [0; 14];
        (resource[0], resource[4]) = (1, 64);
        let mut desc = [0; 16];
        (desc[0], desc[1], desc[6], desc[10]) = (DXGI_FORMAT_R32_TYPELESS.0 as u32, 1, 1, 0x1000);
        View::Placed(false, resource, desc)
    }

    /// A buffer view slot the title freed keeps its place among the buffer
    /// slots until it goes back to the pool: the worker makes no texture there
    /// before that, whatever its record names.
    #[test]
    fn ahead_leaves_a_freed_buffer_slot_until_it_goes_back() {
        let Some(mut s) = Streamed::new() else { return };
        let (hosted, at) = streamed(true);
        let handle = s.handle(&hosted);
        s.heap.note_buffer(0, Some(&streamed_buffer_view()), By::Write, 0);
        s.heap.buffer_slot_freeing(0);
        let key = s.write(0, streamed_view(handle), true);
        assert!(!s.make(0, By::Ahead));
        assert_eq!(s.state(0), (0, 0, None));
        assert!(s.heap.is_buffer_bit(0) && s.heap.buffer_slot_held(0));
        // The control.
        s.heap.buffer_slot_returning(0);
        assert!(s.make(0, By::Ahead));
        assert_eq!(s.state(0), (key, at, None));
        assert!(!s.heap.is_buffer_bit(0));
    }

    /// What the buffer views' rebinds know of a slot (the copy it shows, its
    /// swap for an older list, a refusal) stands while the worker leaves the
    /// slot, and ends once it makes a texture there, as with a title write; a
    /// rebind still queued for the buffer then leaves the texture alone.
    #[test]
    fn ahead_ends_a_buffer_slots_rebinds_only_by_making_the_slot() {
        static BYTES: [u8; 64] = [0; 64];
        let Some(mut s) = Streamed::new() else { return };
        let copy = Shadow::test_fed(&BYTES);
        let (hosted, at) = streamed(false);
        let handle = s.handle(&hosted);
        let users = s.heap.buffer_users.clone();
        let older_list = users.read();
        let stripe = s.heap.stripes.at(0);
        let installed = |heap: &HostHeap| {
            let slot = heap.made_locks[stripe].0.lock().unwrap();
            (slot.shown.get(&0).map(Arc::as_ptr), slot.refused.contains_key(&0))
        };
        let replayed = || {
            let mut refreshes = Vec::new();
            older_list.refreshes(&mut refreshes);
            refreshes.len()
        };
        let mut batch = Vec::new();
        {
            let mut slot = s.heap.made_locks[stripe].0.lock().unwrap();
            users.publish(&mut slot, 0, Some(copy.clone()), Some(&mut batch), Some((0x1000, 8)));
            slot.refused.insert(0, (retry_view().key, Arc::downgrade(&copy)));
        }
        s.heap.note_buffer(0, Some(&streamed_buffer_view()), By::Write, 0);
        users.queue(0, retry_view(), &AtomicBool::new(false));
        assert_eq!(s.heap.buffer_changes().0, [0]);

        let key = s.write(0, streamed_view(handle), true);
        assert!(!s.make(0, By::Ahead), "the texture is not copied yet");
        assert_eq!(installed(&s.heap), (Some(Arc::as_ptr(&copy)), true));
        assert_eq!(replayed(), 1);
        assert!(s.heap.is_buffer_bit(0) && s.heap.buffer_changes().0.is_empty());

        hosted.set_sent(1);
        assert!(s.make(0, By::Ahead));
        assert_eq!(s.state(0), (key, at, None));
        assert_eq!(installed(&s.heap), (None, false));
        assert_eq!(replayed(), 0);
        assert!(!s.heap.is_buffer_bit(0));
        assert_eq!(s.heap.buffer_changes().0, [0], "the next pass looks at the slot again");

        batch.clear();
        let pending = users.pending().remove(&0).expect("queued above");
        assert!(s.heap.make_from(0, s.slot(0), By::Drain, Again::Rebind(pending, &mut batch)).is_none());
        assert!(batch.is_empty());
        assert_eq!(s.state(0), (key, at, None));
    }

    /// The drain has a held slot due, the worker makes it first, and the title
    /// writes the slot again, which is held anew: the drain, coming to the slot
    /// it found due, does not end the new hold.
    #[test]
    fn a_due_slot_made_ahead_and_held_again_keeps_its_new_hold() {
        let Some(mut s) = Streamed::new() else { return };
        let ((first, first_at), (second, second_at)) = (streamed(false), streamed(false));
        let (first_handle, second_handle) = (s.handle(&first), s.handle(&second));
        let first_key = s.write(0, streamed_view(first_handle), true);
        assert!(s.make(0, By::Drain));
        first.set_sent(1);
        assert_eq!(crate::texevents::due(), [s.slot(0)]);
        assert_eq!(s.state(0), (0, 0, Some(true)));
        assert!(s.make(0, By::Ahead));
        assert_eq!(s.state(0), (first_key, first_at, None));

        let second_key = s.write(0, streamed_view(second_handle), true);
        assert!(s.make(0, By::Drain));
        crate::texevents::tried(s.slot(0));
        assert_eq!(s.state(0), (first_key, first_at, Some(false)), "held for the second texture");
        second.set_sent(1);
        assert!(s.make(0, By::Ahead));
        assert_eq!(s.state(0), (second_key, second_at, None));
    }

    /// The title writes back the record a slot shows while the slot-upkeep
    /// worker writes the slot from the one between: the write is not taken for
    /// one that changes nothing, and the slot shows its record in the end.
    #[test]
    fn a_record_written_back_under_the_workers_write_is_made() {
        let Some(mut s) = Streamed::new() else { return };
        let ((first, first_at), (second, second_at)) = (streamed(true), streamed(true));
        let (first_handle, second_handle) = (s.handle(&first), s.handle(&second));
        let key = s.write(0, streamed_view(first_handle), true);
        assert!(s.make(0, By::Ahead));
        assert_eq!(s.state(0), (key, first_at, None));
        let (i, generation) = (key as u32, (key >> 32) as u32);
        assert!(s.heap.can_skip_same_write(0, i, generation, key), "the control: the slot shows the record");

        let second_key = s.write(0, streamed_view(second_handle), true);
        let (slot, heap) = (s.slot(0), std::ptr::from_ref::<HostHeap>(&s.heap) as usize);
        let skipped = Arc::new(Mutex::new(None));
        let seen = Arc::clone(&skipped);
        *s.heap.ahead_slot.hook.lock().unwrap() = Some(Arc::new(move |_: u32| {
            // SAFETY: the test's heap, which is there while it makes a slot.
            let heap = unsafe { &*(heap as *const HostHeap) };
            crate::texevents::slot_writing(slot, key);
            super::super::write_words(slot, i, generation, Some([0; 5]));
            *seen.lock().unwrap() = Some(heap.can_skip_same_write(0, i, generation, key));
        }));
        assert!(s.make(0, By::Ahead));
        *s.heap.ahead_slot.hook.lock().unwrap() = None;
        assert_eq!(*skipped.lock().unwrap(), Some(!crate::perf_flags::slot_take_over()));
        assert_eq!(s.state(0), (second_key, second_at, None));
        // What the title's write does then, once the worker is done.
        assert!(s.make(0, By::Write));
        assert_eq!(s.state(0), (key, first_at, None));
    }

    /// A slot's key is gone from before its record is read until the making
    /// ends; a making that leaves the slot gives it back, and one that finds
    /// the record the slot shows takes nothing.
    #[test]
    fn a_making_takes_the_slots_key_and_gives_it_back_if_it_leaves_the_slot() {
        if !crate::perf_flags::slot_take_over() {
            return;
        }
        let Some(mut s) = Streamed::new() else { return };
        let ((shown, shown_at), (waiting, _)) = (streamed(true), streamed(false));
        let (shown_handle, waiting_handle) = (s.handle(&shown), s.handle(&waiting));
        let key = s.write(0, streamed_view(shown_handle), true);
        assert!(s.make(0, By::Ahead));
        {
            let (words, taken) = s.heap.take_over(0, s.slot(0), key);
            assert_eq!((words[1], words[2]), (key as u32, (key >> 32) as u32));
            assert!(taken.is_none());
            assert_eq!(s.state(0).0, key);
        }
        let next = s.write(0, streamed_view(waiting_handle), true);
        {
            let (words, taken) = s.heap.take_over(0, s.slot(0), key);
            assert_eq!((words[1], words[2]), (next as u32, (next >> 32) as u32));
            assert!(taken.is_some());
            assert_eq!(s.state(0).0, REMADE_AWAY);
        }
        assert_eq!(s.state(0), (key, shown_at, None), "left as it was, with its key");
        assert!(!s.make(0, By::Ahead), "the texture is not copied yet");
        assert_eq!(s.state(0), (key, shown_at, None));
        // A slot that shows nothing, or lost its key before, has none to take.
        for none in [0, REMADE_AWAY] {
            assert!(s.heap.take_over(0, s.slot(0), none).1.is_none());
        }
        assert_eq!(s.state(0).0, key);
    }

    /// A making takes the slot's key between the two reads of the path that
    /// takes no lock: what it read of the record does not count, and it goes on
    /// under the stripe.
    #[test]
    fn a_key_taken_behind_the_lock_free_read_sends_it_to_the_stripe() {
        if !crate::perf_flags::desc_mirror_fast()
            || crate::perf_flags::fast_view_copy() != crate::perf_flags::SwitchMode::On
        {
            return;
        }
        let Some(mut s) = Streamed::new() else { return };
        let (hosted, at) = streamed(true);
        let handle = s.handle(&hosted);
        let key = s.write(0, streamed_view(handle), true);
        assert!(s.make(0, By::Ahead));
        let (heap, slot) = (&*s.heap, s.slot(0));
        super::super::read_tests::watched_read(
            || heap.mirror_by_discard(0, slot, By::Write),
            || {
                heap.made[0].store(REMADE_AWAY, Relaxed);
                false
            },
        );
        assert_eq!(s.state(0), (key, at, None), "made under the stripe, with its key again");
    }

    /// A slot made again by a thread that did not write its record loses its
    /// key before the record is read, though it is made as at a write.
    #[test]
    fn a_slot_remade_apart_from_its_writer_loses_its_key_first() {
        if !crate::perf_flags::slot_take_over() {
            return;
        }
        let Some(mut s) = Streamed::new() else { return };
        let ((first, _), (second, second_at)) = (streamed(true), streamed(true));
        let (first_handle, second_handle) = (s.handle(&first), s.handle(&second));
        s.write(0, streamed_view(first_handle), true);
        assert!(s.make(0, By::Ahead));
        let key = s.write(0, streamed_view(second_handle), true);
        let (heap, slot) = (&*s.heap, s.slot(0));
        let mut taken = false;
        super::super::read_tests::watched_read(
            || heap.remake_apart(0, slot, By::Write),
            || {
                taken = heap.made[0].load(Relaxed) == REMADE_AWAY;
                !taken
            },
        );
        assert!(taken, "the record was read with the slot's old key in place");
        assert_eq!(s.state(0), (key, second_at, None));
    }

    /// A slot of a replaced pool that the title has made again from its very
    /// record has no key while the sweep makes it once more.
    #[test]
    fn a_slot_swept_again_has_no_key_while_it_is_written() {
        if !crate::perf_flags::desc_mirror_fast() {
            return;
        }
        let Some(mut s) = Streamed::new() else { return };
        let (hosted, at) = streamed(true);
        let handle = s.handle(&hosted);
        let key = s.write(0, streamed_view(handle), true);
        assert!(s.make(0, By::Ahead));
        let (heap, slot) = (&*s.heap, s.slot(0));
        std::thread::scope(|scope| {
            // The making stops where it is to keep the resource.
            let kept = heap.kept[0].lock().unwrap();
            scope.spawn(move || heap.remake_retired(0, slot));
            let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while heap.made[0].load(Acquire) == key && std::time::Instant::now() < until {
                std::thread::yield_now();
            }
            let during = heap.made[0].load(Acquire);
            drop(kept);
            assert_eq!(during, 0, "the slot had its key while it was written");
        });
        assert_eq!(s.state(0), (key, at, None));
    }

    /// The pre-resolve worker makes a slot null whose new record names memory
    /// with no copy: the copy the slot showed before goes, though nothing makes
    /// the slot again.
    #[test]
    fn a_slot_the_preresolve_worker_makes_null_lets_go_of_its_copy() {
        static BYTES: [u8; 64] = [0; 64];
        let Some(s) = Streamed::new() else { return };
        let copy = Shadow::test_fed(&BYTES);
        let held = Arc::strong_count(&copy);
        s.heap.buffer_users.publish(&mut s.heap.lock_stripe(0), 0, Some(copy.clone()), None, None);
        s.heap.made[0].store(7 << 32 | 7, Relaxed);
        assert_eq!(Arc::strong_count(&copy), held + 1);
        s.write(0, streamed_buffer_view(), false);
        let (heap, slot) = (&*s.heap, s.slot(0));
        std::thread::scope(|scope| {
            scope.spawn(move || {
                crate::shadow::set_preresolve_worker_thread();
                let mut batch = HeapResolveBatch::default();
                assert!(matches!(heap.mirror_heap_slot_preresolve(0, slot, &mut batch), PreResolveSlot::Deferred));
                batch.flush(heap);
            });
        });
        assert_eq!(s.state(0).0, 0);
        assert_eq!(Arc::strong_count(&copy), held);
    }

    /// `XIAOHU_BYTE_VIEWS=0` turns byte offset views off here as well as in
    /// `crate::byteviews`.
    #[test]
    fn byte_views_off_makes_no_view_by_byte_offset() {
        crate::host::alone_in_process::alone(
            module_path!(),
            "byte_views_off_makes_no_view_by_byte_offset",
            &[("XIAOHU_BYTE_VIEWS", "0")],
            || {
                let Some(host) = host() else {
                    eprintln!("no host GPU; skipped");
                    return;
                };
                assert!(by_offset_support(&host.device).is_none());
                if !crate::host::on_wine() {
                    assert!(srv_exceeds_element_limit(&host.device, 1 << 30, 16, 4), "held to 4 GiB by element");
                }
            },
        );
    }

    /// The worker and the drain go over the same held slots at once: every slot
    /// shows its texture after, whoever made it, and none is still held.
    #[test]
    fn worker_and_drain_at_once_lose_no_held_slot() {
        const ROUNDS: usize = 100;
        let Some(mut s) = Streamed::new() else { return };
        let texture = streamed_texture();
        let at = raw(&texture);
        for round in 0..ROUNDS {
            let hosted = Hosted::with_test_texture(texture.clone(), 1 << 18);
            let handle = s.handle(&hosted);
            let keys: Vec<u64> = (0..STREAMED_SLOTS).map(|i| s.write(i, streamed_view(handle), true)).collect();
            for i in 0..STREAMED_SLOTS {
                assert!(s.make(i, By::Drain));
                assert_eq!(s.state(i).2, Some(false), "round {round}: slot {i} is held for its copy");
            }
            hosted.set_sent(1);
            let begin = std::sync::Barrier::new(2);
            let (heap, start) = (&*s.heap, s.start);
            let index = |slot: u64| ((slot - start) / 32) as u32;
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    let mut slots = Vec::new();
                    begin.wait();
                    crate::texevents::held_copied(&mut slots);
                    for &slot in &slots {
                        heap.make_from(index(slot), slot, By::Ahead, Again::No);
                    }
                });
                begin.wait();
                for slot in crate::texevents::due() {
                    heap.make_from(index(slot), slot, By::Drain, Again::No);
                    crate::texevents::tried(slot);
                }
            });
            for (i, &key) in (0..).zip(&keys) {
                assert_eq!(s.state(i), (key, at, None), "round {round}: slot {i}");
            }
        }
    }

    /// The running worker makes a slot handed to it, and a held one once its
    /// copy has run and a submission lands; a slot of a heap the title dropped
    /// since is skipped.
    ///
    /// Runs in a fresh process with `XIAOHU_SLOT_UPKEEP=1` because our tree
    /// keeps the slot-upkeep worker opt-in (default OFF) while still verifying
    /// the worker end-to-end without spawning it in the shared test process.
    #[test]
    fn the_worker_makes_written_and_held_slots_and_skips_a_dropped_heap() {
        crate::host::alone_in_process::alone(
            module_path!(),
            "the_worker_makes_written_and_held_slots_and_skips_a_dropped_heap",
            &[("XIAOHU_SLOT_UPKEEP", "1")],
            the_worker_makes_written_and_held_slots_and_skips_a_dropped_heap_body,
        );
    }

    fn the_worker_makes_written_and_held_slots_and_skips_a_dropped_heap_body() {
        use super::super::{FUNCTIONS, Heap, HeapDesc, make_ahead, shader_heaps_change, upkeep};
        let Some(mut s) = Streamed::new() else { return };
        // (The heap's own host heap: the records are those of `s`.)
        let Some(host_heap) = HostHeap::new(false, 64) else { return };
        let heap = Box::new(Heap {
            object: crate::object::Object::new(&FUNCTIONS),
            desc: HeapDesc::views(STREAMED_SLOTS),
            start: s.start,
            memory: None,
            host: std::sync::OnceLock::from(Arc::new(host_heap)),
            pending: Default::default(),
        });
        let entry = (heap.start, heap.end(), std::ptr::from_ref::<Heap>(&heap) as usize);
        shader_heaps_change(|heaps| heaps.push(entry));
        let made = |index: u32| {
            let host = heap.host.get().expect("a host view heap");
            host.made[index as usize].load(std::sync::atomic::Ordering::Relaxed)
        };
        // (Bounds a failure only.)
        let reaches = |index: u32, key: u64| {
            let began = std::time::Instant::now();
            while made(index) != key {
                assert!(began.elapsed().as_secs() < 60, "the worker did not make slot {index}");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        };
        let ((copied, _), (late, _)) = (streamed(true), streamed(false));
        let (copied, late_handle) = (s.handle(&copied), s.handle(&late));
        let key = s.write(0, streamed_view(copied), true);
        upkeep::written(s.slot(0));
        reaches(0, key);

        let key = s.write(1, streamed_view(late_handle), true);
        super::super::mirror_now(s.slot(1));
        assert_eq!(crate::texevents::test_hold(s.slot(1)), Some(false));
        late.set_sent(1);
        super::super::wake_slot_upkeep_after_landing();
        reaches(1, key);

        s.write(2, streamed_view(copied), true);
        s.write(3, streamed_view(copied), true);
        assert!(make_ahead(s.slot(2)), "the control: the heap is there");
        drop(heap);
        assert!(!make_ahead(s.slot(3)));
    }

    /// One description asked of the texture accepts and refuses the views that
    /// one asked for each question did, and gives them the same format.
    #[test]
    fn an_event_view_is_judged_the_same_from_one_description() {
        if host().is_none() {
            eprintln!("no host GPU; skipped");
            return;
        }
        let texture = streamed_texture();
        // Format, dimension, mapping, padding, first level, levels: levels in
        // and past the texture, formats of its family, of another and none.
        let (mut fit, mut unfit) = (0, 0);
        for format in [28, 29, 87, 71, 2, 41, 0] {
            for [first, levels] in [[0, 1], [0, u32::MAX], [0, 2], [1, 1], [0, 0]] {
                for dimension in [4, 5, 8] {
                    let words = [format, dimension, 0x1688, 0, first, levels, 0, 1, 0, 0];
                    let (mut once, mut each) = (srv_desc(&words), srv_desc(&words));
                    let took = event_view_fits(&texture, &mut once);
                    let takes = fits(&texture, Some(&mut each.Format), false, &[])
                        && in_texture(&texture, &view_words(&each), 4, false);
                    assert_eq!((took, once.Format), (takes, each.Format), "{words:?}");
                    *(if took { &mut fit } else { &mut unfit }) += 1;
                }
            }
        }
        assert!(fit > 0 && unfit > 0, "{fit} fit, {unfit} do not");
    }

    /// The sweep of a replaced alias pool's slots does not write a slot
    /// while the slot-upkeep worker has it reserved: the worker writes the
    /// slot's descriptor with the stripe let go, and what it shows after.
    #[test]
    fn a_replaced_pools_sweep_waits_for_the_upkeep_workers_write() {
        let Some(host) = host() else {
            eprintln!("no host GPU; skipped");
            return;
        };
        let Some(heap) = HostHeap::new(false, 4) else { return };
        let Some(buffer) = host.uav_buffer(crate::hostmem::Pool::Bind, 1 << 16) else { return };
        const RETIRED: u64 = u64::MAX - 7;
        static BYTES: [u8; 64] = [0; 64];
        crate::poolheap::tag_for_test(&buffer, RETIRED);
        heap.keep(0, Some(buffer));
        assert!(heap.keeps(0));
        // The slot showed a buffer: its copy is held beside the resource.
        let copy = Shadow::test_fed(&BYTES);
        let held = Arc::strong_count(&copy);
        heap.buffer_users.publish(&mut heap.lock_stripe(0), 0, Some(copy.clone()), None, None);
        assert_eq!(Arc::strong_count(&copy), held + 1);
        // Records that name no view: the sweep makes the slot null.
        let records = [0u128; 8];
        let base = records.as_ptr() as u64;
        let reserved = heap.ahead_slot.try_reserve(0).expect("no worker has a slot here");
        std::thread::scope(|scope| {
            let sweep = scope.spawn(|| heap.retire_pool_slots(&[RETIRED], base, 32));
            let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while heap.ahead_slot.waiters.load(std::sync::atomic::Ordering::Acquire) == 0
                && !sweep.is_finished()
                && std::time::Instant::now() < until
            {
                std::thread::yield_now();
            }
            assert!(!sweep.is_finished(), "the sweep went on while the worker had the slot");
            assert!(heap.keeps(0), "the sweep changed the slot while the worker had it");
            drop(reserved);
            assert_eq!(sweep.join().unwrap(), (1, 0));
        });
        assert!(!heap.keeps(0));
        assert_eq!(Arc::strong_count(&copy), held, "the swept slot lets go of the buffer's copy too");
    }

    /// A walk after a replaced alias pool looks at the slots that show a
    /// resource of a pool and at no others, finds each of them however it was
    /// filled, and stops looking at one that shows something else since.
    #[test]
    fn a_walk_for_a_replaced_pool_looks_at_its_slots_alone() {
        let Some(host) = host() else {
            eprintln!("no host GPU; skipped");
            return;
        };
        let Some(heap) = HostHeap::new(false, 4096) else { return };
        let buffer = || host.uav_buffer(crate::hostmem::Pool::Bind, 1 << 16);
        const RETIRED: u64 = u64::MAX - 8;
        let Some(pooled) = buffer() else { return };
        // (Other tests note resources too, and an address is used again.)
        let others: Vec<_> = (0..8).filter_map(|_| buffer()).collect();
        let Some(other) = others.iter().find(|other| !super::poolslots::may_be_placed(raw(other))) else { return };
        crate::poolheap::tag_for_test(&pooled, RETIRED);
        for index in 100..600 {
            heap.keep(index, Some(other.clone()));
        }
        heap.keep(1, Some(pooled.clone()));
        heap.keep(300, Some(pooled.clone()));
        heap.keep_shown(4095, &pooled);
        let looked = || heap.pool_slots.looked.swap(0, std::sync::atomic::Ordering::Relaxed);
        let each = |slots: u64| if crate::perf_flags::pool_slot_marks() { slots } else { 4096 };
        assert_eq!(heap.count_retired_pool_slots(&[]), 3);
        assert_eq!(looked(), each(3));
        assert_eq!(heap.count_retired_pool_slots(&[RETIRED]), 0, "a pool in use is not counted");
        assert_eq!(looked(), each(3));
        // A look for another pool's heaps goes over the same slots and finds none.
        let records = vec![0u128; 2 * 4096];
        let base = records.as_ptr() as u64;
        assert!(heap.slots_placed_in(&[usize::MAX], |index| base + u64::from(index) * 32).is_empty());
        assert_eq!(looked(), each(3));

        // Written over by the title, by either way a slot is filled.
        heap.keep(300, Some(other.clone()));
        heap.keep_shown(1, other);
        heap.keep(2, Some(pooled.clone()));
        assert_eq!(heap.count_retired_pool_slots(&[]), 2);
        assert_eq!(looked(), each(2));

        // The records name no view: the slots of the pool are made null.
        assert_eq!(heap.retire_pool_slots(&[RETIRED], base, 32), (2, 0));
        assert_eq!(looked(), each(2));
        assert_eq!(heap.count_retired_pool_slots(&[]), 0);
        assert_eq!(looked(), each(0));
        assert!(!heap.keeps(2) && !heap.keeps(4095));
        assert!(heap.keeps(1) && heap.keeps(300) && heap.keeps(599), "slots of other resources stay");
    }

    #[test]
    fn ahead_slot_rejects_idle_sentinel_without_waiting() {
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let ahead = AheadSlot::new();
            ahead.wait_not(u32::MAX);
            assert!(!ahead.is_reserved(u32::MAX));
            assert!(!ahead.try_reserve_raw(u32::MAX));
            let _guard = ahead.try_reserve(0).expect("slot zero is valid");
            assert!(ahead.is_reserved(0));
            tx.send(()).unwrap();
        });
        rx.recv_timeout(std::time::Duration::from_secs(5)).expect("idle sentinel must not park");
        worker.join().unwrap();
    }

    #[test]
    fn ahead_slot_failed_reservations_preserve_the_owner() {
        let ahead = Arc::new(AheadSlot::new());
        let guard = ahead.try_reserve(3).expect("initial reservation");
        let other = Arc::clone(&ahead);
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            for index in [4, 3] {
                assert!(other.try_reserve(index).is_none());
                assert!(other.is_reserved(3));
            }
            tx.send(()).unwrap();
        });
        rx.recv_timeout(std::time::Duration::from_secs(5)).expect("contender must return");
        worker.join().unwrap();
        drop(guard);
        assert!(ahead.try_reserve(4).is_some());
    }

    #[test]
    fn ahead_slot_out_of_range_skips_locked_stripes() {
        if host().is_none() {
            eprintln!("no host GPU; skipped");
            return;
        }
        let heap = Arc::new(HostHeap::new(false, 64).expect("a host view heap"));
        let last = heap.count - 1;
        heap.apart(last, || {
            assert!(heap.made_locks[heap.stripes.at(last)].0.try_lock().is_err());
        });
        #[cfg(feature = "diagnostics")]
        assert_eq!(heap.describe_slot(last).as_deref(), Some("null"));

        let texture = streamed_texture();
        let other = Arc::clone(&heap);
        let locks: Vec<_> = heap.made_locks.iter().map(|stripe| stripe.0.lock().unwrap()).collect();
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            for index in [u32::MAX, other.count] {
                #[cfg(feature = "diagnostics")]
                assert!(other.describe_slot(index).is_none());
                assert!(!other.unmake_shown(index, 0, &texture));
                assert_eq!(other.apart(index, || index), index);
            }
            tx.send(()).unwrap();
        });
        let result = rx.recv_timeout(std::time::Duration::from_secs(5));
        drop(locks);
        result.expect("invalid indices must bypass all stripes");
        worker.join().unwrap();
    }

    /// `AheadSlot` reservation lets sibling slots on the same stripe lock the
    /// stripe mutex without blocking, while a colliding caller on the reserved
    /// slot releases the stripe mutex before parking so it never stalls
    /// siblings either. Unwinding clears the reservation cleanly.
    #[test]
    fn ahead_slot_unblocks_sibling_slots_and_serializes_same_slot_without_holding_stripe() {
        let ahead = AheadSlot::new();
        let stripe = Mutex::new(0usize);

        let guard = {
            let _lock = stripe.lock().unwrap();
            ahead.try_reserve(0).expect("idle ahead slot reserves cleanly")
        };
        assert!(ahead.is_reserved(0));
        assert!(!ahead.is_reserved(64));

        // Sibling slot on the same stripe acquires immediately while slot 0 is reserved.
        {
            let mut n = stripe.try_lock().expect("stripe must be free during off-lock D3D12 work");
            *n += 1;
        }

        // A caller colliding on slot 0 drops the stripe before parking, leaving
        // the stripe free for sibling slots while it waits.
        let entered = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            let collider = scope.spawn(|| {
                loop {
                    let mut n = stripe.lock().unwrap();
                    if ahead.is_reserved(0) {
                        drop(n);
                        ahead.wait_not(0);
                        continue;
                    }
                    *n += 10;
                    entered.store(true, std::sync::atomic::Ordering::Release);
                    break;
                }
            });
            let mut parked = false;
            let park_deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while std::time::Instant::now() < park_deadline {
                if ahead.waiters.load(std::sync::atomic::Ordering::Acquire) != 0 {
                    parked = true;
                    break;
                }
                std::thread::yield_now();
            }
            assert!(parked, "same-slot caller never parked on AheadSlot");
            assert!(!entered.load(std::sync::atomic::Ordering::Acquire));
            {
                let mut n = stripe.try_lock().expect("collider must drop stripe before waiting");
                *n += 100;
            }
            drop(guard);
            collider.join().unwrap();
        });
        assert!(entered.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(*stripe.lock().unwrap(), 111);

        // Unwinding while holding an AheadGuard releases the reservation.
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = ahead.try_reserve(3).expect("idle after release");
            panic!("simulated D3D12 unwind");
        }));
        assert!(unwound.is_err());
        assert!(!ahead.is_reserved(3));
        assert!(ahead.try_reserve(3).is_some());
    }

    /// Contention regression on live D3D12: while `make_ahead` is in its D3D12
    /// phase for slot 0, neither `SHADER_HEAPS` nor slot 0's `made_locks`
    /// stripe is held. Heap teardown (`SHADER_HEAPS.write()`), sibling work on
    /// the same stripe, and a colliding `apart(0)` (which yields the stripe
    /// before parking) all proceed without blocking each other.
    #[test]
    fn ahead_releases_shader_heaps_and_stripe_across_d3d12_create_srv() {
        use super::super::{
            FUNCTIONS, Heap, HeapDesc, SHADER_HEAPS, clear_returning_slot_alive, make_ahead, shader_heaps_change,
        };

        let Some(mut s) = Streamed::new() else { return };
        let count = 256u32;
        let Some(host_heap) = HostHeap::new(false, count) else {
            return;
        };
        let host_arc = Arc::new(host_heap);
        let mut records = Some(vec![0u128; 2 * count as usize]);
        let start = records.as_mut().unwrap().as_mut_ptr() as u64;
        let slot_addr = |i: u32| start + u64::from(i) * 32;

        let heap = Box::new(Heap {
            object: crate::object::Object::new(&FUNCTIONS),
            desc: HeapDesc::views(count),
            start,
            memory: None,
            host: std::sync::OnceLock::from(Arc::clone(&host_arc)),
            pending: Default::default(),
        });
        let entry = (heap.start, heap.end(), std::ptr::from_ref::<Heap>(&heap) as usize);
        shader_heaps_change(|heaps| heaps.push(entry));

        let (hosted_a, at_a) = streamed(true);
        let (hosted_b, at_b) = streamed(true);
        let handle_a = s.handle(&hosted_a);
        let handle_b = s.handle(&hosted_b);

        let write_slot = |index: u32, handle: u64| {
            let [i, generation] = super::super::words_for(streamed_view(handle));
            let key = u64::from(generation) << 32 | u64::from(i);
            crate::texevents::slot_writing(slot_addr(index), key);
            super::super::write_words(slot_addr(index), i, generation, Some([0; 5]));
            key
        };
        let key_a = write_slot(0, handle_a);
        let stripe_idx = host_arc.stripes.at(0);
        let sibling = (1..count).find(|&i| host_arc.stripes.at(i) == stripe_idx);
        let key_b = sibling.map(|b| write_slot(b, handle_b));

        let entered = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        {
            let entered = Arc::clone(&entered);
            let release = Arc::clone(&release);
            *host_arc.ahead_slot.hook.lock().unwrap() = Some(Arc::new(move |idx| {
                if idx == 0 {
                    *entered.0.lock().unwrap() = true;
                    entered.1.notify_all();
                    let mut go = release.0.lock().unwrap();
                    while !*go {
                        go = release.1.wait(go).unwrap();
                    }
                }
            }));
        }

        let apart_ran = std::sync::atomic::AtomicBool::new(false);
        struct ReleaseOnDrop(Arc<(Mutex<bool>, std::sync::Condvar)>);
        impl Drop for ReleaseOnDrop {
            fn drop(&mut self) {
                *self.0.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
                self.0.1.notify_all();
            }
        }
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| make_ahead(slot_addr(0)));
            let _release_guard = ReleaseOnDrop(Arc::clone(&release));

            // Wait until `make_ahead` is in its off-lock D3D12 phase.
            {
                let mut hit = entered.0.lock().unwrap();
                while !*hit {
                    hit = entered.1.wait(hit).unwrap();
                }
            }

            // 1. `SHADER_HEAPS` is not held: a write lock (heap drop) succeeds immediately.
            assert!(
                SHADER_HEAPS.try_write().is_ok(),
                "SHADER_HEAPS must not be held across By::Ahead D3D12 calls"
            );

            // 2. Slot 0's stripe is not held: sibling slot on the exact same stripe
            //    runs `apart` and `mirror_by` without blocking.
            assert!(
                host_arc.made_locks[stripe_idx].0.try_lock().is_ok(),
                "made_locks stripe must not be held across By::Ahead D3D12 calls"
            );
            if let (Some(b), Some(kb)) = (sibling, key_b) {
                host_arc.apart(b, || {});
                assert!(host_arc.mirror_by(b, slot_addr(b), By::Drain).is_some());
                assert_eq!(host_arc.made[b as usize].load(std::sync::atomic::Ordering::Relaxed), kb);
                assert_eq!(host_arc.kept_by(b).map(|r| raw(&r)), Some(at_b));
            }

            // 3. A colliding `apart(0)` waits on AheadSlot without holding the stripe.
            let collider = scope.spawn(|| {
                host_arc.apart(0, || {
                    apart_ran.store(true, std::sync::atomic::Ordering::Release);
                });
            });
            let mut parked = false;
            let park_deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while std::time::Instant::now() < park_deadline {
                if host_arc.ahead_slot.waiters.load(std::sync::atomic::Ordering::Acquire) != 0 {
                    parked = true;
                    break;
                }
                std::thread::yield_now();
            }
            assert!(parked, "colliding apart(0) never parked on AheadSlot");
            assert!(!apart_ran.load(std::sync::atomic::Ordering::Acquire));
            assert!(
                host_arc.made_locks[stripe_idx].0.try_lock().is_ok(),
                "colliding apart(0) must release stripe before parking on AheadSlot"
            );

            // 4. Dropping BOTH `Heap` and its source descriptor storage while
            //    the worker is in Phase 2 does not deadlock or dereference freed
            //    source memory: Phase 1 already snapshotted the record under
            //    `SHADER_HEAPS` + stripe, and `Arc<HostHeap>` pins the D3D12 heap.
            drop(heap);
            drop(records.take());

            // Release the D3D12 phase; both worker and collider complete cleanly.
            drop(_release_guard);
            assert!(worker.join().unwrap());
            collider.join().unwrap();
        });

        *host_arc.ahead_slot.hook.lock().unwrap() = None;
        assert!(apart_ran.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(host_arc.made[0].load(std::sync::atomic::Ordering::Relaxed), key_a);
        assert_eq!(host_arc.kept_by(0).map(|r| raw(&r)), Some(at_a));
        // A call after `Heap::drop` + freeing source memory must skip without reading it.
        assert!(!make_ahead(slot_addr(0)));

        // 5. `clear_returning_slot_alive` reads the cleared record under
        //    `SHADER_HEAPS` + stripe, then drops both before `null_view`, and
        //    never touches source memory after Phase 1.
        let mut ret_records = Some(vec![0u128; 2 * count as usize]);
        let ret_start = ret_records.as_mut().unwrap().as_mut_ptr() as u64;
        let ret_heap = Box::new(Heap {
            object: crate::object::Object::new(&FUNCTIONS),
            desc: HeapDesc::views(count),
            start: ret_start,
            memory: None,
            host: std::sync::OnceLock::from(Arc::clone(&host_arc)),
            pending: Default::default(),
        });
        let ret_entry = (ret_heap.start, ret_heap.end(), std::ptr::from_ref::<Heap>(&ret_heap) as usize);
        shader_heaps_change(|heaps| heaps.push(ret_entry));
        let null_saw_unlocked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ret_entered = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let ret_release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        {
            let host_for_hook = Arc::clone(&host_arc);
            let null_saw_unlocked = Arc::clone(&null_saw_unlocked);
            let ret_entered = Arc::clone(&ret_entered);
            let ret_release = Arc::clone(&ret_release);
            *host_arc.ahead_slot.hook.lock().unwrap() = Some(Arc::new(move |idx| {
                if idx == 0 {
                    let locks_free = SHADER_HEAPS.try_write().is_ok()
                        && host_for_hook.made_locks[stripe_idx].0.try_lock().is_ok();
                    null_saw_unlocked.store(locks_free, std::sync::atomic::Ordering::Release);
                    *ret_entered.0.lock().unwrap() = true;
                    ret_entered.1.notify_all();
                    let mut go = ret_release.0.lock().unwrap();
                    while !*go {
                        go = ret_release.1.wait(go).unwrap();
                    }
                }
            }));
        }
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| clear_returning_slot_alive(ret_start, true));
            let _release_guard = ReleaseOnDrop(Arc::clone(&ret_release));
            {
                let mut hit = ret_entered.0.lock().unwrap();
                while !*hit {
                    hit = ret_entered.1.wait(hit).unwrap();
                }
            }
            drop(ret_heap);
            drop(ret_records.take());
            drop(_release_guard);
            worker.join().unwrap();
        });
        *host_arc.ahead_slot.hook.lock().unwrap() = None;
        assert!(
            null_saw_unlocked.load(std::sync::atomic::Ordering::Acquire),
            "clear_returning_slot_alive must not hold SHADER_HEAPS or made_locks across null_view"
        );
        assert_eq!(host_arc.made[0].load(std::sync::atomic::Ordering::Relaxed), 0);
        assert!(host_arc.kept_by(0).is_none());

        crate::texevents::test_forget(slot_addr(0));
        if let Some(b) = sibling {
            crate::texevents::test_forget(slot_addr(b));
        }
        crate::texevents::test_forget(ret_start);
    }
}

/// The free-run search of [`super::HostHeap::dynamic`], on its own.
#[cfg(test)]
mod free_run_tests {
    use super::{free_run, search_order};

    fn ring(taken: &str) -> Vec<bool> {
        taken.bytes().map(|b| b == b'x').collect()
    }

    /// A run that begins before `next` and runs past it is found: the first
    /// part of the search (from `next` to the end) cannot see it.
    #[test]
    fn a_run_that_lies_across_next_is_found() {
        let t = ring("xx....xx");
        assert_eq!(free_run(&t, 2, 4), Some(2));
        // The same ring with `next` past the run's end: found from the start.
        assert_eq!(free_run(&t, 6, 4), Some(2));
        // One free slot short of a run: none.
        assert_eq!(free_run(&t, 2, 5), None);
        // A run never wraps past the end of the ring: the free slots 6, 7, 0 and 1
        // are four, but not in a row on the ring.
        assert_eq!(free_run(&ring("..xxxx.."), 6, 4), None);
        // From the start the first fit is the run at 0, not the wrap.
        assert_eq!(free_run(&ring("..xxxx.."), 0, 2), Some(0));
    }

    /// From 0 each slot is looked at once: a failed search on a fragmented
    /// ring does not go over its first slots again under the lock.
    #[test]
    fn from_zero_each_slot_is_looked_at_once() {
        assert!(search_order(8, 0, 3).eq(0..8));
        assert_eq!(free_run(&ring(".x.x.x.x"), 0, 3), None);
        // From elsewhere the search comes back n - 1 slots past `next`.
        assert!(search_order(8, 5, 3).eq((5..8).chain(0..7)));
        assert!(search_order(8, 9, 3).eq(0..8));
    }

    #[test]
    fn nothing_free_or_too_long() {
        assert_eq!(free_run(&ring("xxxx"), 1, 1), None);
        assert_eq!(free_run(&ring("...."), 0, 5), None);
        assert_eq!(free_run(&ring("...."), 0, 0), None);
        assert_eq!(free_run(&ring("...."), 9, 4), Some(0));
    }

    #[test]
    fn heap_pass_preresolve_batched_buffer_removal_preserves_concurrent_reinsert() {
        use std::collections::BTreeSet;
        use std::sync::atomic::{AtomicU64, Ordering};

        let is_buffer = [AtomicU64::new(0), AtomicU64::new(0)];
        let mut slots = BTreeSet::new();
        for idx in [10u32, 20, 30, 70] {
            is_buffer[(idx as usize) >> 6].fetch_or(1u64 << (idx & 63), Ordering::Release);
            slots.insert(idx);
        }

        // Simulate lock-free atomic clear of slots 10, 20, 70 during parallel heap pass.
        let mut removed = Vec::new();
        for idx in [10u32, 20, 70] {
            let prev = is_buffer[(idx as usize) >> 6].fetch_and(!(1u64 << (idx & 63)), Ordering::Release);
            assert_ne!(prev & (1u64 << (idx & 63)), 0);
            removed.push(idx);
        }

        // Simulate a concurrent writer re-inserting slot 20 before flush_removed_buffers runs.
        let prev20 = is_buffer[0].fetch_or(1u64 << 20, Ordering::Release);
        assert_eq!(prev20 & (1u64 << 20), 0);
        let _ = slots.insert(20);

        super::flush_removed_buffers_into(&is_buffer, &mut slots, &mut removed);
        assert!(removed.is_empty());
        assert!(!slots.contains(&10));
        assert!(slots.contains(&20), "concurrently re-inserted slot must not be removed");
        assert!(slots.contains(&30));
        assert!(!slots.contains(&70));
    }

    /// The joined table says of a slot what the table of strides and the table of shifts
    /// say, whichever is written, in any order, and the two hold what they held without it.
    #[test]
    fn the_joined_table_follows_both_tables() {
        use std::sync::Arc;
        use xiaohu_shader::emit::{JOINED_SHIFT, SHIFT_STRUCTURE, SLOT_STRIDES_COUNT, VIEW_INTEGER, VIEW_SIGNED};

        let table = || vec![0u32; SLOT_STRIDES_COUNT as usize];
        let (mut s, mut h, mut j) = (table(), table(), table());
        let joined = Arc::new(super::Joined::new((), j.as_mut_ptr()));
        let mut strides = super::Strides::with_held((), s.as_mut_ptr(), 16);
        strides.joined = Some(joined.clone());
        let mut shifts = super::Shifts::new((), h.as_mut_ptr());
        shifts.joined = Some(joined.clone());
        // SAFETY: the tables outlive the asks; one thread.
        let at = |t: &Vec<u32>, i: usize| unsafe { t.as_ptr().add(i).read_volatile() };
        let marks = VIEW_INTEGER | VIEW_SIGNED;
        // (slot 20 lies past what `Strides` holds a copy of)
        for slot in [5u32, 20, SLOT_STRIDES_COUNT - 1] {
            let i = slot as usize;
            strides.write(slot, marks | 8);
            super::write_shift(Some(&shifts), slot, 12);
            assert_eq!((at(&s, i), at(&h, i), at(&j, i)), (marks | 8, 12, marks | 8 | 12 << 24));
            strides.write(slot, 16_383);
            assert_eq!((at(&s, i), at(&h, i), at(&j, i)), (16_383, 12, 16_383 | 12 << 24));
            super::write_shift(Some(&shifts), slot, 4);
            assert_eq!((at(&s, i), at(&h, i), at(&j, i)), (16_383, 4, 16_383 | 4 << 24));
            // A slot that shows a ray-tracing structure: no raw view, no shift.
            super::write_shift(Some(&shifts), slot, SHIFT_STRUCTURE);
            assert_eq!((at(&h, i), at(&j, i)), (SHIFT_STRUCTURE, 16_383));
            // Its stride goes alone (a slot found stale), then its shift.
            super::write_shift(Some(&shifts), slot, 8);
            strides.write(slot, 0);
            assert_eq!(at(&j, i), 8 << 24);
            super::write_shift(Some(&shifts), slot, 0);
            assert_eq!(at(&j, i), 0);
        }
        for made in 0..8u32 {
            assert_eq!(super::joined_whole([0, 1, 2].map(|k| made >> k & 1 != 0)), made == 7);
        }
        // Past the table: nothing.
        strides.write(SLOT_STRIDES_COUNT, 4);
        super::write_shift(Some(&shifts), SLOT_STRIDES_COUNT, 4);
        // Two writers of one slot, one of each kind: the mapping ends with both last words.
        struct Both(Arc<super::Joined<()>>);
        // SAFETY: as `Joined<ID3D12Resource>`: a dword is stored under its lock only, and
        // `j` outlives the threads.
        unsafe impl Sync for Both {}
        impl Both {
            fn write(&self, bits: u32, val: u32) {
                self.0.write(7, bits, val);
            }
        }
        let both = Both(joined.clone());
        std::thread::scope(|scope| {
            let both = &both;
            scope.spawn(move || (0..20_000u32).for_each(|n| both.write(JOINED_SHIFT, (n & 3) << 26)));
            scope.spawn(move || (0..20_000u32).for_each(|n| both.write(!JOINED_SHIFT, n & 0xFFF)));
        });
        assert_eq!(at(&j, 7), (19_999 & 0xFFF) | (19_999 & 3) << 26);
    }

    #[test]
    fn write_shift_bumps_epoch_only_on_change() {
        use std::sync::atomic::Ordering;

        let mut backing = vec![0u32; xiaohu_shader::emit::SLOT_STRIDES_COUNT as usize];
        let shifts = super::Shifts::new((), backing.as_mut_ptr());
        assert_eq!(shifts.epoch.load(Ordering::Acquire), 0);

        // Writing 0 when already 0 does not bump epoch.
        super::write_shift(Some(&shifts), 5, 0);
        assert_eq!(shifts.epoch.load(Ordering::Acquire), 0);

        // Changing 0 -> 8 bumps epoch and writes backing.
        super::write_shift(Some(&shifts), 5, 8);
        assert_eq!(shifts.epoch.load(Ordering::Acquire), 1);
        assert_eq!(backing[5], 8);

        // Writing 8 again is idempotent (no epoch bump).
        super::write_shift(Some(&shifts), 5, 8);
        assert_eq!(shifts.epoch.load(Ordering::Acquire), 1);

        // Rewriting in place 8 -> 4 (or back to 0) bumps epoch again.
        super::write_shift(Some(&shifts), 5, 4);
        assert_eq!(shifts.epoch.load(Ordering::Acquire), 2);
        assert_eq!(backing[5], 4);
        super::write_shift(Some(&shifts), 5, 0);
        assert_eq!(shifts.epoch.load(Ordering::Acquire), 3);
        assert_eq!(backing[5], 0);
    }
}

#[cfg(test)]
mod view_limit_tests {
    use super::{PORTABLE_VIEWS, UNCAPPED_VIEWS, wide_view_heap_fits_caps};
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_BINDING_TIER_1, D3D12_RESOURCE_BINDING_TIER_2, D3D12_RESOURCE_BINDING_TIER_3,
    };

    #[test]
    fn nvidia_tier3_one_million_cap_skips_wide_probe() {
        assert!(!wide_view_heap_fits_caps(
            Some(D3D12_RESOURCE_BINDING_TIER_3.0),
            Some(PORTABLE_VIEWS),
            UNCAPPED_VIEWS,
        ));
    }

    #[test]
    fn wide_tier3_cap_allows_wide_probe() {
        assert!(wide_view_heap_fits_caps(
            Some(D3D12_RESOURCE_BINDING_TIER_3.0),
            Some(UNCAPPED_VIEWS),
            UNCAPPED_VIEWS,
        ));
        assert!(wide_view_heap_fits_caps(
            Some(D3D12_RESOURCE_BINDING_TIER_3.0),
            Some(u32::MAX),
            UNCAPPED_VIEWS,
        ));
    }

    #[test]
    fn tier1_and_tier2_skip_wide_probe_when_options19_unavailable() {
        assert!(!wide_view_heap_fits_caps(
            Some(D3D12_RESOURCE_BINDING_TIER_1.0),
            None,
            UNCAPPED_VIEWS,
        ));
        assert!(!wide_view_heap_fits_caps(
            Some(D3D12_RESOURCE_BINDING_TIER_2.0),
            Some(0),
            UNCAPPED_VIEWS,
        ));
    }

    #[test]
    fn tier3_without_options19_keeps_fallback_probe() {
        assert!(wide_view_heap_fits_caps(
            Some(D3D12_RESOURCE_BINDING_TIER_3.0),
            None,
            UNCAPPED_VIEWS,
        ));
        assert!(wide_view_heap_fits_caps(None, Some(0), UNCAPPED_VIEWS));
    }
}

#[cfg(all(test, feature = "diagnostics"))]
mod drawstat_tests {
    use super::drawstat::{BUFFER_NONE, OTHER, READABLE_EMPTY, readable_bucket};

    #[test]
    fn readable_empty_views_do_not_fall_into_other() {
        assert_eq!(readable_bucket(OTHER, true), READABLE_EMPTY);
        assert_eq!(readable_bucket(OTHER, false), OTHER);
        assert_eq!(readable_bucket(BUFFER_NONE, false), BUFFER_NONE);
    }
}

#[cfg(test)]
mod draw_bind_host_tests {
    use super::{D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW, resolve_buffer_slot, typed_store_support, typed_store_with};
    use std::sync::atomic::AtomicU8;
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    fn fresh_table() -> [AtomicU8; 193] {
        [const { AtomicU8::new(0) }; 193]
    }

    #[test]
    fn typed_store_retries_failed_feature_query_but_caches_unsupported() {
        let failed = || typed_store_support(None);
        assert_eq!(failed(), None);
        assert_eq!(typed_store_support(Some(Default::default())), Some(false));
        let table = fresh_table();
        let overflow = Mutex::new(Vec::new());
        let legacy = Mutex::new(Vec::new());
        for (format, fast) in [(28, true), (300, true), (28, false)] {
            assert!(!typed_store_with(format, fast, &table, &overflow, &legacy, |_| failed()));
            assert!(typed_store_with(format, fast, &table, &overflow, &legacy, |_| {
                typed_store_support(Some(D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW))
            }));
        }
    }

    #[test]
    fn typed_store_probes_off_lock_in_both_modes() {
        let fast = fresh_table();
        let overflow = Mutex::new(Vec::new());
        let legacy = Mutex::new(Vec::new());

        let mut probes = 0usize;
        assert!(typed_store_with(28, true, &fast, &overflow, &legacy, |_| {
            assert!(overflow.try_lock().is_ok(), "fast probe must not lock overflow");
            assert!(legacy.try_lock().is_ok(), "fast probe must not lock legacy");
            probes += 1;
            Some(true)
        }));
        assert!(typed_store_with(28, true, &fast, &overflow, &legacy, |_| {
            panic!("fast hit must not probe again");
        }));
        assert!(!typed_store_with(87, true, &fast, &overflow, &legacy, |_| {
            probes += 1;
            Some(false)
        }));
        assert!(!typed_store_with(87, true, &fast, &overflow, &legacy, |_| {
            panic!("fast false hit must not probe again");
        }));

        assert!(typed_store_with(300, true, &fast, &overflow, &legacy, |f| {
            assert_eq!(f, 300);
            assert!(overflow.try_lock().is_ok(), "overflow mutex must be dropped before probe");
            assert!(legacy.try_lock().is_ok(), "overflow probe must not lock legacy");
            probes += 1;
            Some(true)
        }));
        assert!(typed_store_with(300, true, &fast, &overflow, &legacy, |_| {
            panic!("overflow hit must not probe again");
        }));

        assert!(typed_store_with(28, false, &fast, &overflow, &legacy, |_| {
            assert!(legacy.try_lock().is_ok(), "legacy probe must not hold its mutex");
            probes += 1;
            Some(true)
        }));
        assert!(legacy.try_lock().is_ok(), "legacy mutex must be released after return");
        assert!(typed_store_with(28, false, &fast, &overflow, &legacy, |_| {
            panic!("legacy hit must not probe again");
        }));

        assert!(!typed_store_with(300, false, &fast, &overflow, &legacy, |f| {
            assert_eq!(f, 300);
            assert!(legacy.try_lock().is_ok(), "legacy probe must not hold its mutex");
            assert!(overflow.try_lock().is_ok(), "legacy probe must not lock overflow");
            probes += 1;
            Some(false)
        }));
        assert!(legacy.try_lock().is_ok(), "legacy mutex must be released after return");
        assert!(!typed_store_with(300, false, &fast, &overflow, &legacy, |_| {
            panic!("legacy overflow-range hit must not probe again");
        }));
        assert_eq!(probes, 5);
    }

    #[test]
    fn typed_store_legacy_keeps_first_published_result() {
        let fast = Arc::new(fresh_table());
        let overflow = Arc::new(Mutex::new(Vec::new()));
        let legacy = Arc::new(Mutex::new(Vec::new()));
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();

        let (f1, o1, l1) = (Arc::clone(&fast), Arc::clone(&overflow), Arc::clone(&legacy));
        let t1 = std::thread::spawn(move || {
            typed_store_with(28, false, &f1, &o1, &l1, |fmt| {
                assert_eq!(fmt, 28);
                entered_tx.send(()).unwrap();
                release_rx.recv_timeout(Duration::from_secs(5)).expect("release signal");
                Some(true)
            })
        });

        entered_rx.recv_timeout(Duration::from_secs(5)).expect("legacy probe entered");
        assert!(legacy.try_lock().is_ok(), "legacy probe must not hold its mutex");

        assert!(!typed_store_with(28, false, &fast, &overflow, &legacy, |_| Some(false)));

        release_tx.send(()).unwrap();
        assert!(!t1.join().unwrap());
        assert!(legacy.try_lock().is_ok(), "legacy mutex must be released after return");
    }

    #[test]
    fn typed_store_none_host_does_not_poison_any_cache() {
        let fast = fresh_table();
        let overflow = Mutex::new(Vec::new());
        let legacy = Mutex::new(Vec::new());

        assert!(!typed_store_with(10, true, &fast, &overflow, &legacy, |_| None));
        assert!(typed_store_with(10, true, &fast, &overflow, &legacy, |_| Some(true)));

        assert!(!typed_store_with(250, true, &fast, &overflow, &legacy, |_| None));
        assert!(typed_store_with(250, true, &fast, &overflow, &legacy, |_| Some(true)));

        assert!(!typed_store_with(10, false, &fast, &overflow, &legacy, |_| {
            assert!(legacy.try_lock().is_ok(), "legacy probe must not hold its mutex");
            None
        }));
        assert!(
            legacy.try_lock().is_ok(),
            "legacy mutex must be released after None probe returns false"
        );
        assert!(typed_store_with(10, false, &fast, &overflow, &legacy, |_| Some(true)));
    }

    #[test]
    fn selected_buffer_slot_skips_duplicate_eviction_only_when_extent_matches() {
        let backing = Box::new([0u8; 64]);
        let start = backing.as_ptr() as usize;
        let addr = start as u64;
        let _guard = crate::bufobj::TestUploaded::register(start, backing.len());
        let selected = Some(((addr, 64), Some("preselected")));
        assert_eq!(
            resolve_buffer_slot(selected, addr, 64, true, |_, _| panic!("duplicate lookup")),
            Some("preselected")
        );
        assert!(crate::bufobj::in_one(start, 64), "duplicate eviction");
    }

    #[test]
    fn buffer_uav_evicts_before_lookup_for_new_or_changed_extents() {
        let backing = Box::new([0u8; 64]);
        let start = backing.as_ptr() as usize;
        let addr = start as u64;
        for selected in [None, Some(((addr, 32), Some("short"))), Some(((addr + 16, 64), Some("shifted")))] {
            let _guard = crate::bufobj::TestUploaded::register(start, backing.len());
            let find = |a, len| {
                assert_eq!((a, len), (addr, 64));
                Some(if crate::bufobj::in_one(start, 64) { "uploaded" } else { "mirror" })
            };
            assert_eq!(resolve_buffer_slot(None, addr, 64, false, find), Some("uploaded"));
            assert_eq!(resolve_buffer_slot(selected, addr, 64, true, find), Some("mirror"));
        }
    }
}
