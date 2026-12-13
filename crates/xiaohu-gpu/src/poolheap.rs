//! The title's alias pool on the host: its resources' host copies share
//! memory where the title has them share physical pages.
//!
//! The title's render targets, the other textures its passes write and its
//! pass-lifetime buffers lie in one reservation, the alias pool, whose
//! address pages show few physical pages: resources whose passes do not
//! overlap are given the same pages.
//! A drive as a Series S had 1,739 MiB of addresses over 360 MiB of pages.
//! A host copy of memory of its own for each resource holds what the
//! addresses come to, not what the pages do: 1,072 MiB for the 530
//! resources used in one run, 1,645 for all 644.
//!
//! Here the pool's resources are placed in one heap, and two of them
//! overlap in it only if the title has them share a physical page. That
//! restriction is what makes the title's own records enough: the title
//! takes a resource into use by a barrier from the undefined layout, with
//! the discard flag or a clear behind it for a texture, and at that barrier
//! puts every resource that shares a page with it back to undefined
//! (`crate::barriers` passes them unchanged), which is what D3D12 asks of
//! resources that share memory. Two resources the title does not have
//! share get no such barriers between them, however far apart their passes
//! are, so they never overlap here. The title's pages cannot be followed
//! page by page: it gives a resource pages that are not next to each
//! other, and a placed resource is one range of its heap. So the layer
//! packs them itself under the restriction, which came to 387 MiB for
//! those 530 resources and 476 for the 644.
//!
//! **The members** are the title's objects at addresses in the pool
//! ([`member`], at `crate::resource` `create_at_address`; [`gone`] at their
//! end). The title places the pool and creates every object of it before
//! any is used, at start-up and again at a frame reset, where it frees the
//! reservation and takes a new one.
//!
//! **The layout** of a reservation is made at the first host copy asked
//! for in it ([`texture`], [`buffer`]): each member's size and alignment
//! from the device, the physical pages under it from `xiaohu_hle`
//! (`crate::regions::pool_pages`), the members packed largest first at the
//! lowest offset where everything they would overlap shares a page with
//! them, and a heap of what that comes to. A host whose heaps hold one kind
//! of resource gets a heap for targets, one for other textures and one for
//! buffers. A member made after the layout, or whose description is not
//! the one laid out, gets memory of its own as before (counted).
//!
//! A placed resource holds its heap (private data), so the heap of a layout
//! the title has replaced goes with the last resource in it. The title
//! releases its members before it places the pool again, but a view slot
//! keeps what it shows until something looks at the slot, and the title need
//! not write it again: so a replaced layout is kept here ([`Replaced`]) while
//! a submission has the slots that still show a resource in its heaps made
//! again from their records (`crate::host` `let_replaced_pools_go`), and
//! until nothing is placed in them.
//!
//! Sharing is for a card that has no room for a host copy each
//! (`crate::cardmem::share_pool`); with room, nothing here is used.
//!
//! The memory of a texture taken into use holds what the member before it
//! left: `crate::barriers` gives it zeros where the title's shaders may read
//! it unwritten.
//!
//! Lock order: [`STATE`] is taken under a texture's own lock
//! (`crate::resource` `hosted`); a buffer's copy asks for its place with no
//! lock of `crate::shadow`'s held. Under it only the reservations' lock
//! (`crate::regions`) is taken, and `xiaohu_hle`'s table of pages is
//! asked without waiting for it. A place is fixed per member and nothing
//! is reserved by asking: a copy made and let go unused (another thread's
//! was stored first) leaves nothing behind.
//! A submission takes it for its look at the replaced layouts with only its
//! own lock held, and never while it looks at or makes slots.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_FEATURE_D3D12_OPTIONS, D3D12_FEATURE_DATA_D3D12_OPTIONS, D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES, D3D12_HEAP_FLAG_NONE,
    D3D12_HEAP_FLAGS, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
    D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_HEAP_TIER_2, ID3D12Heap,
    ID3D12Resource,
};
use windows::core::{GUID, HRESULT, IUnknown, Interface};

use Ordering::Relaxed;

const PAGE: usize = 64 << 10;

/// A title object at an address of the pool.
struct Member {
    /// The object (several may be made at one address; the last is the
    /// member).
    object: usize,
    /// The end of its title memory.
    end: usize,
    /// Its host copy's description (a buffer's: its bytes on 64 KiB), and
    /// the formats a texture's host copy is made castable to
    /// (`crate::formatviews::casts_for`).
    desc: D3D12_RESOURCE_DESC,
    casts: Box<[u32]>,
}

/// Byte range of a resource placed in an alias-pool heap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PoolSpan {
    pub(crate) pool_id: u64,
    pub(crate) heap: usize,
    pub(crate) offset: u64,
    pub(crate) size: u64,
    /// Whether this member's placed `[offset, offset + size)` overlaps at least
    /// one other member in the same heap (`lay_out`).
    pub(crate) has_overlap: bool,
}

impl PoolSpan {
    /// Whether `self` and `other` occupy overlapping byte ranges in the same
    /// alias-pool layout and heap.
    #[inline]
    pub(crate) fn overlaps(self, other: Self) -> bool {
        self.size > 0
            && other.size > 0
            && self.pool_id == other.pool_id
            && self.heap == other.heap
            && self.offset < other.offset.saturating_add(other.size)
            && other.offset < self.offset.saturating_add(self.size)
    }
}

/// Where a member's host copy lies.
struct Place {
    heap: usize,
    offset: u64,
    size: u64,
    has_overlap: bool,
    desc: D3D12_RESOURCE_DESC,
}

/// A reservation's layout.
struct Layout {
    /// Unique monotonic id for this layout (stored as private data on every
    /// resource placed in its heaps so retired-pool descriptor slots can be
    /// identified without ABA on raw COM pointers).
    id: u64,
    range: (usize, usize),
    /// Which placement of the pool it is of
    /// (`crate::regions::pool_placements`).
    placement: u64,
    heaps: Vec<ID3D12Heap>,
    places: HashMap<usize, Place>,
}

/// Frames a retired alias pool waits before arming its GPU-fence token for
/// `HostHeap::kept` cleanup: matches the title's `g_frame_render_counter + 2`
/// wait (`crate::texevents::LINGER_FRAMES`) so any command list recorded on a
/// title thread across the reset has closed and been submitted.
pub(crate) const POOL_RETIRE_FRAMES: u64 = 2;

/// Parses `XIAOHU_POOL_RETIRE` / `VICTORY_POOL_RETIRE` (default ON; `0`/`off`/
/// `false`/`no` disables retired alias-pool descriptor slot cleanup for bisecting).
pub(crate) fn parse_pool_retire_env(raw: Option<&str>) -> bool {
    !matches!(
        raw.map(str::trim).map(str::to_ascii_lowercase).as_deref(),
        Some("0" | "off" | "false" | "no")
    )
}

/// Whether retired alias-pool `HostHeap::kept` cleanup is enabled (read once at
/// start; ON by default, `XIAOHU_POOL_RETIRE=0` / `VICTORY_POOL_RETIRE=0` turns
/// it off).
pub(crate) fn pool_retire_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("XIAOHU_POOL_RETIRE")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("VICTORY_POOL_RETIRE")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            });
        let on = parse_pool_retire_env(raw.as_deref());
        tracing::info!(
            "alias pool: retired-pool descriptor slot cleanup {} (XIAOHU_POOL_RETIRE / VICTORY_POOL_RETIRE, settle {} frames + GPU fence)",
            if on { "on" } else { "off" },
            POOL_RETIRE_FRAMES
        );
        on
    })
}

/// Ensures the one-line startup log for `XIAOHU_POOL_RETIRE` is emitted once.
pub(crate) fn log_pool_retire_setting() {
    let _ = pool_retire_enabled();
}

thread_local! {
    static IN_DESCRIPTOR_MAKE: Cell<u32> = const { Cell::new(0) };
}

/// RAII scope marking texture host copies created during descriptor-slot
/// materialisation (`descriptor::wait_for`, `descriptor::make_waiting`) so
/// `plan_pending_inits` knows a placed texture may be accessed bindlessly
/// without appearing in a command list's explicit `named` set.
pub(crate) struct DescriptorInitGuard;

impl Drop for DescriptorInitGuard {
    fn drop(&mut self) {
        IN_DESCRIPTOR_MAKE.with(|c| c.set(c.get().saturating_sub(1)));
    }
}

pub(crate) fn descriptor_init_scope() -> DescriptorInitGuard {
    IN_DESCRIPTOR_MAKE.with(|c| c.set(c.get().saturating_add(1)));
    DescriptorInitGuard
}

/// A newly placed alias-pool texture waiting for its one-time
/// `UNDEFINED -> initial_layout` `DISCARD` barrier (`XIAOHU_ALIAS_INIT`).
pub(crate) struct PendingInit {
    pub(crate) texture: ID3D12Resource,
    pub(crate) raw: usize,
    pub(crate) layout: u32,
    pub(crate) span: PoolSpan,
    pub(crate) from_descriptor: bool,
    pub(crate) created_frame: u64,
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for PendingInit {}

/// Metadata needed by [`plan_pending_inits`] (allows pure unit testing without
/// live D3D12 COM objects).
pub(crate) trait PendingMeta {
    fn raw(&self) -> usize;
    fn layout(&self) -> u32;
    fn span(&self) -> PoolSpan;
    fn from_descriptor(&self) -> bool;
    fn created_frame(&self) -> u64;
}

impl PendingMeta for PendingInit {
    fn raw(&self) -> usize {
        self.raw
    }
    fn layout(&self) -> u32 {
        self.layout
    }
    fn span(&self) -> PoolSpan {
        self.span
    }
    fn from_descriptor(&self) -> bool {
        self.from_descriptor
    }
    fn created_frame(&self) -> u64 {
        self.created_frame
    }
}

/// Alias-pool textures explicitly named by one command list in a submission.
#[derive(Default)]
pub(crate) struct ListPoolUsage {
    pub(crate) raws: HashSet<usize>,
    pub(crate) spans: Vec<(usize, PoolSpan)>,
}

impl ListPoolUsage {
    /// Whether this command list names any texture other than `raw` whose
    /// alias-pool byte span overlaps `span`.
    pub(crate) fn overlaps_other(&self, raw: usize, span: PoolSpan) -> bool {
        self.spans.iter().any(|&(other_raw, other_span)| other_raw != raw && other_span.overlaps(span))
    }
}

/// Safe discard-initialisation plan for one host submission.
pub(crate) struct InitPlan<T> {
    /// Discard-initialise on `GRAPHICS` ahead of this submission's lists.
    pub(crate) before_submission: Vec<T>,
    /// Discard-initialise immediately before `runs[list_idx]` (in ascending
    /// `list_idx` order) so earlier lists in the same submission finish reading
    /// any overlapping pool member first.
    pub(crate) before_list: Vec<(usize, Vec<T>)>,
    /// Leave queued in `TO_INIT` for a later submission (avoids clobbering
    /// overlapping live pool members).
    pub(crate) deferred: Vec<T>,
    /// Dropped without issuing a synthetic `DISCARD` because a pre-list discard
    /// could clobber a live overlapping member (same-list overlap, typed-compute
    /// non-compute-layout earlier overlap, or aged-out unreferenced overlapping
    /// member). The title's own in-list `UNDEFINED` transition initialises it.
    pub(crate) skipped: Vec<T>,
}

/// Partitions queued alias-pool initialisations against `list_uses` of the
/// submission about to run so no `DISCARD` executes ahead of a list that still
/// reads an overlapping pool member.
pub(crate) fn plan_pending_inits<T: PendingMeta>(
    pending: Vec<T>,
    list_uses: &[ListPoolUsage],
    is_compute_queue: bool,
    compute_typed: bool,
    own_submission: bool,
    current_frame: u64,
) -> InitPlan<T> {
    let mut before_submission = Vec::new();
    let mut by_list: BTreeMap<usize, Vec<T>> = BTreeMap::new();
    let mut deferred = Vec::new();
    let mut skipped = Vec::new();

    for item in pending {
        let raw = item.raw();
        let span = item.span();
        if let Some(first_idx) = list_uses.iter().position(|u| u.raws.contains(&raw)) {
            // If the same list also uses a different overlapping pool member,
            // a pre-list DISCARD would destroy that member before the list
            // reads it. Skip synthetic discard and rely on the title's own
            // in-list UNDEFINED -> target barrier.
            if list_uses[first_idx].overlaps_other(raw, span) {
                skipped.push(item);
                continue;
            }
            if !is_compute_queue {
                if first_idx == 0 {
                    before_submission.push(item);
                } else {
                    by_list.entry(first_idx).or_default().push(item);
                }
            } else {
                let earlier_overlap = (0..first_idx).any(|j| list_uses[j].overlaps_other(raw, span));
                if !earlier_overlap {
                    before_submission.push(item);
                } else if !compute_typed || crate::barriers::is_compute_layout(item.layout()) {
                    by_list.entry(first_idx).or_default().push(item);
                } else {
                    // Never fall back to `before_submission` when an earlier list
                    // in this COMPUTE submission uses an overlapping member: a
                    // GRAPHICS discard ahead of the submission would clobber it.
                    skipped.push(item);
                }
            }
            continue;
        }

        // Not named explicitly by any list in this submission.
        if span.has_overlap {
            // An overlapping peer may be live across submissions or frames;
            // never eagerly discard an unreferenced overlapping member. Drop
            // without discard after POOL_RETIRE_FRAMES so TO_INIT cannot leak.
            if current_frame > item.created_frame().saturating_add(POOL_RETIRE_FRAMES) {
                skipped.push(item);
            } else {
                deferred.push(item);
            }
            continue;
        }

        // Disjoint member (`!span.has_overlap`): cannot clobber any other pool
        // member across submissions or frames.
        let any_overlap = list_uses.iter().any(|u| u.overlaps_other(raw, span));
        if any_overlap || own_submission {
            deferred.push(item);
        } else if item.from_descriptor() || current_frame > item.created_frame() {
            before_submission.push(item);
        } else {
            deferred.push(item);
        }
    }

    InitPlan {
        before_submission,
        before_list: by_list.into_iter().collect(),
        deferred,
        skipped,
    }
}

static TO_INIT: Mutex<Vec<PendingInit>> = Mutex::new(Vec::new());
/// Lock-free fast-path count so steady-state submissions never touch `TO_INIT`.
static TO_INIT_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Whether any placed alias-pool texture is currently awaiting discard init.
#[inline]
pub(crate) fn has_pending_init() -> bool {
    TO_INIT_COUNT.load(Ordering::Acquire) != 0
}

/// Queues `texture`, just placed in the alias pool's heap in host layout
/// `layout` at `span`, for one-time discard initialisation (`XIAOHU_ALIAS_INIT`).
pub(crate) fn to_init(texture: &ID3D12Resource, layout: u32, span: PoolSpan) {
    let from_descriptor = IN_DESCRIPTOR_MAKE.with(|c| c.get() > 0);
    let created_frame = crate::frame::current();
    let entry = PendingInit {
        raw: texture.as_raw() as usize,
        texture: texture.clone(),
        layout,
        span,
        from_descriptor,
        created_frame,
    };
    let mut all = TO_INIT.lock().unwrap_or_else(|e| e.into_inner());
    all.push(entry);
    TO_INIT_COUNT.store(all.len(), Ordering::Release);
}

/// Plans all queued alias-pool initialisations for a submission with
/// `list_uses`, re-queuing deferred items so they wait for a safe submission.
pub(crate) fn take_planned_inits(
    list_uses: &[ListPoolUsage],
    is_compute_queue: bool,
    compute_typed: bool,
    own_submission: bool,
    current_frame: u64,
) -> (Vec<PendingInit>, Vec<(usize, Vec<PendingInit>)>, usize) {
    if TO_INIT_COUNT.load(Ordering::Acquire) == 0 {
        return (Vec::new(), Vec::new(), 0);
    }
    let mut all = TO_INIT.lock().unwrap_or_else(|e| e.into_inner());
    if all.is_empty() {
        TO_INIT_COUNT.store(0, Ordering::Release);
        return (Vec::new(), Vec::new(), 0);
    }
    let pending = std::mem::take(&mut *all);
    let plan = plan_pending_inits(
        pending,
        list_uses,
        is_compute_queue,
        compute_typed,
        own_submission,
        current_frame,
    );
    let deferred_count = plan.deferred.len();
    let skipped_count = plan.skipped.len();
    *all = plan.deferred;
    TO_INIT_COUNT.store(all.len(), Ordering::Release);
    drop(all);
    if skipped_count > 0 {
        let total_skipped = COUNT[INIT_SKIPPED].fetch_add(skipped_count as u64, Relaxed) + skipped_count as u64;
        tracing::debug!(
            skipped = skipped_count,
            total_skipped,
            "alias pool: skipped synthetic discard-init for overlapping placed texture(s); relying on title barrier"
        );
    }
    (plan.before_submission, plan.before_list, deferred_count)
}

/// Records `now` placed alias-pool textures discard-initialised and logs the
/// first batch once at INFO level (subsequent batches at DEBUG).
pub(crate) fn note_initialised(now: usize, deferred: usize, submission: u64, queue_label: &'static str) {
    if now == 0 {
        return;
    }
    let total = COUNT[INITIALISED].fetch_add(now as u64, Relaxed) + now as u64;
    static LOGGED_INIT_ONCE: std::sync::Once = std::sync::Once::new();
    let mut logged_info = false;
    LOGGED_INIT_ONCE.call_once(|| {
        logged_info = true;
        tracing::info!(
            now,
            total,
            deferred,
            submission,
            queue = queue_label,
            "alias pool: placed texture(s) discard-initialised ahead of first use (XIAOHU_ALIAS_INIT)"
        );
    });
    if !logged_info {
        tracing::debug!(
            now,
            total,
            deferred,
            submission,
            queue = queue_label,
            "alias pool: placed texture(s) discard-initialised ahead of first use"
        );
    }
}

static NEXT_POOL_ID: AtomicU64 = AtomicU64::new(1);
static POOLS_ALIVE: AtomicU64 = AtomicU64::new(0);
static HEAPS_ALIVE: AtomicU64 = AtomicU64::new(0);
static BYTES_ALIVE: AtomicU64 = AtomicU64::new(0);
static POOLS_FREED: AtomicU64 = AtomicU64::new(0);

/// Live alias pools and heaps currently alive on the host device:
/// `(pools_alive, heaps_alive, bytes_alive)`. Backed by private-data COM tags
/// on each heap, so counts drop at exact D3D12 heap destruction.
pub(crate) fn alive() -> (u64, u64, u64) {
    (
        POOLS_ALIVE.load(Relaxed),
        HEAPS_ALIVE.load(Relaxed),
        BYTES_ALIVE.load(Relaxed),
    )
}

/// Active layout ids currently held in `STATE.layouts` (non-retired pools).
pub(crate) fn active_pool_ids() -> Vec<u64> {
    let g = state();
    g.as_ref()
        .map(|s| s.layouts.iter().map(|l| l.id).collect())
        .unwrap_or_default()
}

struct PoolLive;

impl PoolLive {
    fn new() -> Arc<Self> {
        POOLS_ALIVE.fetch_add(1, Relaxed);
        Arc::new(Self)
    }
}

impl Drop for PoolLive {
    fn drop(&mut self) {
        POOLS_ALIVE.fetch_sub(1, Relaxed);
        POOLS_FREED.fetch_add(1, Relaxed);
    }
}

/// Private-data COM object attached to every alias-pool `ID3D12Heap` to track
/// exact live heap count, bytes, and live pool count until D3D12 destroys it.
#[repr(C)]
struct PoolHeapTag {
    methods: &'static PoolHeapTagMethods,
    refs: AtomicU32,
    bytes: u64,
    _pool: Arc<PoolLive>,
}

#[repr(C)]
struct PoolHeapTagMethods {
    query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

static POOL_HEAP_TAG_METHODS: PoolHeapTagMethods = PoolHeapTagMethods {
    query: PoolHeapTag::query,
    add_ref: PoolHeapTag::add_ref,
    release: PoolHeapTag::release,
};

/// {C3A9E147-2D4B-4F88-9E12-7A4C0E5B8F31}
const POOL_LIVE_KEY: GUID = GUID::from_u128(0xc3a9e147_2d4b_4f88_9e12_7a4c0e5b8f31);
/// {5D84A712-B630-4C91-A0E3-19F6C4B2D805}
const POOL_ID_KEY: GUID = GUID::from_u128(0x5d84a712_b630_4c91_a0e3_19f6c4b2d805);

impl PoolHeapTag {
    unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        if out.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        // SAFETY: caller's out pointer and live `PoolHeapTag`.
        unsafe {
            if !iid.is_null() && *iid == IUnknown::IID {
                PoolHeapTag::add_ref(this);
                *out = this;
                return windows::Win32::Foundation::S_OK;
            }
            *out = std::ptr::null_mut();
        }
        windows::Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        // SAFETY: live `PoolHeapTag`.
        unsafe { &*this.cast::<PoolHeapTag>() }.refs.fetch_add(1, Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        // SAFETY: live `PoolHeapTag`.
        let left = unsafe { &*this.cast::<PoolHeapTag>() }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            // SAFETY: last reference, allocated by `Box::into_raw` in `track_heap`.
            let tag = unsafe { Box::from_raw(this.cast::<PoolHeapTag>()) };
            HEAPS_ALIVE.fetch_sub(1, Relaxed);
            BYTES_ALIVE.fetch_sub(tag.bytes, Relaxed);
            drop(tag);
        }
        left
    }
}

fn track_heap(heap: &ID3D12Heap, bytes: u64, pool: Arc<PoolLive>) {
    let tag = Box::into_raw(Box::new(PoolHeapTag {
        methods: &POOL_HEAP_TAG_METHODS,
        refs: AtomicU32::new(1),
        bytes,
        _pool: pool,
    }));
    // SAFETY: valid minimal COM object owned by `unknown`.
    let unknown = unsafe { IUnknown::from_raw(tag.cast()) };
    HEAPS_ALIVE.fetch_add(1, Relaxed);
    BYTES_ALIVE.fetch_add(bytes, Relaxed);
    // SAFETY: plain private-data attachment on a live heap; on failure `unknown`
    // drops here and rolls back the counts.
    let _ = unsafe { heap.SetPrivateDataInterface(&POOL_LIVE_KEY, &unknown) };
}

/// Pure two-stage retirement queue for dropped alias-pool layouts:
/// 1. `WaitFrames`: holds `pool_id` until `current_frame >= retire_frame + POOL_RETIRE_FRAMES`
///    so every command list recorded across the reset has been closed and submitted.
/// 2. `WaitFence`: once frame-settled, arms a GPU fence token via `crate::host::retire`
///    and waits until `done` becomes `true` (every submission started or registering
///    through `retire_frame + POOL_RETIRE_FRAMES` has finished on the GPU).
/// Only then is `pool_id` returned for `HostHeap::kept` descriptor-slot cleanup.
#[derive(Default)]
struct RetireQueue {
    entries: Vec<RetireEntry>,
}

struct RetireEntry {
    pool_id: u64,
    stage: RetireStage,
}

enum RetireStage {
    WaitFrames { retire_frame: u64 },
    WaitFence { done: Arc<AtomicBool> },
}

/// Token queued into `crate::host::retire`: drops inside `host::bury` (or under
/// the idle retire gate) only after every submission started or registering at
/// enqueue time has finished on the GPU.
struct PoolFenceToken {
    done: Arc<AtomicBool>,
}

impl Drop for PoolFenceToken {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
    }
}

impl RetireQueue {
    fn push(&mut self, pool_id: u64, retire_frame: u64) {
        if self.entries.iter().any(|e| e.pool_id == pool_id) {
            return;
        }
        self.entries.push(RetireEntry {
            pool_id,
            stage: RetireStage::WaitFrames { retire_frame },
        });
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Advances frame-settled entries into `WaitFence` (calling `arm_fence` to
    /// schedule completion notification after in-flight GPU work) and drains
    /// fence-completed `pool_id`s that are now safe to sweep.
    fn poll(&mut self, current_frame: u64, mut arm_fence: impl FnMut(Arc<AtomicBool>)) -> Vec<u64> {
        let mut ready = Vec::new();
        let mut i = 0;
        while i < self.entries.len() {
            let entry = &mut self.entries[i];
            match &entry.stage {
                RetireStage::WaitFrames { retire_frame } => {
                    if current_frame >= retire_frame.saturating_add(POOL_RETIRE_FRAMES) {
                        let done = Arc::new(AtomicBool::new(false));
                        arm_fence(Arc::clone(&done));
                        if done.load(Ordering::Acquire) {
                            // GPU was already idle when the fence token ran.
                            let finished = self.entries.swap_remove(i);
                            ready.push(finished.pool_id);
                            continue;
                        }
                        entry.stage = RetireStage::WaitFence { done };
                    }
                    i += 1;
                }
                RetireStage::WaitFence { done } => {
                    if done.load(Ordering::Acquire) {
                        let finished = self.entries.swap_remove(i);
                        ready.push(finished.pool_id);
                    } else {
                        i += 1;
                    }
                }
            }
        }
        ready
    }
}

static RETIRE_QUEUE: Mutex<RetireQueue> = Mutex::new(RetireQueue { entries: Vec::new() });
static RETIRE_PENDING: AtomicU64 = AtomicU64::new(0);
static LAST_CHECKED_PLACEMENT: AtomicU64 = AtomicU64::new(0);

fn enqueue_retire(pool_id: u64) {
    if !pool_retire_enabled() {
        return;
    }
    let frame = crate::frame::current();
    let mut q = RETIRE_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let before = q.entries.len();
    q.push(pool_id, frame);
    if q.entries.len() > before {
        RETIRE_PENDING.fetch_add(1, Relaxed);
    }
}

/// Drops any cached layouts whose reservation/placement has been freed by the
/// title and schedules their pool ids for fence-safe descriptor-slot cleanup.
fn retire_stale_layouts() {
    let placement = crate::regions::pool_placements();
    let live = crate::regions::pool_ranges();
    let dropped_ids: Vec<u64> = {
        let mut g = state();
        let Some(s) = g.as_mut() else {
            LAST_CHECKED_PLACEMENT.store(placement, Relaxed);
            return;
        };
        let gone = s.replace(placement, &live);
        s.publish();
        s.refused.retain(|r| r.2 == placement && live.contains(&(r.0, r.1)));
        gone
    };
    LAST_CHECKED_PLACEMENT.store(placement, Relaxed);
    for id in dropped_ids {
        enqueue_retire(id);
    }
}

/// Called from `Host::texture_send` on the submitter thread before the new
/// submission's command lists execute: advances retiring alias pools through
/// `WaitFrames -> WaitFence` and clears/remakes any `HostHeap::kept` slots
/// pointing into fence-completed retired pools.
///
/// Fast path during steady play (no pool retiring, placement unchanged):
/// two relaxed atomic loads.
pub(crate) fn sweep_retired() {
    if !pool_retire_enabled() {
        return;
    }
    let placement = crate::regions::pool_placements();
    if placement != LAST_CHECKED_PLACEMENT.load(Relaxed) {
        retire_stale_layouts();
    }
    if RETIRE_PENDING.load(Relaxed) == 0 {
        return;
    }
    let current_frame = crate::frame::current();
    let mut to_arm: Vec<Arc<AtomicBool>> = Vec::new();
    let ready: Vec<u64> = {
        let mut q = RETIRE_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        let ready = q.poll(current_frame, |done| to_arm.push(done));
        RETIRE_PENDING.store(q.entries.len() as u64, Relaxed);
        ready
    };
    // Queue fence tokens outside `RETIRE_QUEUE` lock so lock order stays clean.
    for done in to_arm {
        crate::host::retire(PoolFenceToken { done });
    }
    if ready.is_empty() {
        return;
    }
    let (nulled, remade) = crate::descriptor::retire_pool_slots(&ready);
    let active = active_pool_ids();
    let remaining_retired_slots = crate::descriptor::count_retired_pool_slots(&active);
    let (pools_alive, heaps_alive, bytes_alive) = alive();
    tracing::info!(
        "alias pool: retired pool(s) {:?}: swept {} kept descriptor slot(s) ({} nulled, {} remade, {} still in retired pools); \
         {} pool(s) alive ({} heap(s), {} MB)",
        ready,
        nulled + remade,
        nulled,
        remade,
        remaining_retired_slots,
        pools_alive,
        heaps_alive,
        bytes_alive >> 20,
    );
}

/// A layout the title replaced: it placed the pool again, or freed the
/// reservation. Nothing is placed in its heaps any more.
struct Replaced {
    placement: u64,
    /// Held here so that a resource placed in one is known by it
    /// ([`heap_of`]): no other heap has its address meanwhile.
    heaps: Vec<ID3D12Heap>,
    /// The view slots that let go of a resource in them, the looks made
    /// for such slots, and when the next is due (`crate::host::now_ms`).
    slots: usize,
    looks: u64,
    due: u64,
}

/// A replaced layout's end here ([`State::ended`], [`State::looked`]).
struct Ended {
    layout: Replaced,
    /// How many resources are still placed in its heaps.
    left: usize,
}

/// The looks made for the slots of a replaced layout, the second this long
/// after the first and each later one that much longer after the one before:
/// the last is 45 seconds after the first.
const LOOKS: u64 = 10;
const LOOK_AGAIN_MS: u64 = 1000;
#[derive(Default)]
struct State {
    /// By address.
    members: BTreeMap<usize, Member>,
    layouts: Vec<Layout>,
    replaced: Vec<Replaced>,
    /// Reservations (with their placement) no heap could be made for: not
    /// tried again.
    refused: Vec<(usize, usize, u64)>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for State {}

impl State {
    /// The layouts of placements before `placement`, and of reservations
    /// not in `live`, are replaced. Returns their pool ids for retired-pool
    /// cleanup.
    fn replace(&mut self, placement: u64, live: &[(usize, usize)]) -> Vec<u64> {
        let mut dropped_ids = Vec::new();
        for l in self.layouts.extract_if(.., |l| l.placement < placement || !live.contains(&l.range)) {
            dropped_ids.push(l.id);
            self.replaced.push(Replaced { placement: l.placement, heaps: l.heaps, slots: 0, looks: 0, due: 0 });
        }
        dropped_ids
    }

    /// Takes the replaced layouts with nothing placed in their heaps
    /// (`left`: how many resources are).
    fn ended(&mut self, left: impl Fn(&Replaced) -> usize) -> Vec<Ended> {
        self.replaced.extract_if(.., |r| left(r) == 0).map(|layout| Ended { layout, left: 0 }).collect()
    }

    /// The slots of replaced layouts were looked for at time `now`, and
    /// `slots` of them let go of resources in a layout's heaps (`None`: that
    /// layout was not looked for). Takes the ones with nothing placed in
    /// their heaps now, and those looked for [`LOOKS`] times.
    fn looked(
        &mut self,
        now: u64,
        slots: impl Fn(&Replaced) -> Option<usize>,
        left: impl Fn(&Replaced) -> usize,
    ) -> Vec<Ended> {
        for r in &mut self.replaced {
            if let Some(slots) = slots(r) {
                r.slots += slots;
                r.looks += 1;
                r.due = now + LOOK_AGAIN_MS * r.looks;
            }
        }
        let mut ended = self.ended(&left);
        ended.extend(self.replaced.extract_if(.., |r| r.looks >= LOOKS).map(|layout| Ended { left: left(&layout), layout }));
        ended
    }

    /// Tells [`replaced_due`] what there is to look at.
    fn publish(&self) {
        OLDEST.store(self.layouts.iter().map(|l| l.placement).min().unwrap_or(u64::MAX), Relaxed);
        DUE.store(self.replaced.iter().map(|r| r.due).min().unwrap_or(u64::MAX), Relaxed);
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

/// The earliest placement a layout stands for, and when the next look for
/// the slots of a replaced one is due (`u64::MAX`: none): what
/// [`replaced_due`] goes by without the lock.
static OLDEST: AtomicU64 = AtomicU64::new(u64::MAX);
static DUE: AtomicU64 = AtomicU64::new(u64::MAX);

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

// Since the start.
const LAID_OUT: usize = 0;
const PLACED_TEXTURES: usize = 1;
const PLACED_BUFFERS: usize = 2;
/// A host copy asked for at a pool address that the layout does not have
/// (made after it), and one whose description is not the one laid out.
const LATE: usize = 3;
const UNLIKE: usize = 4;
/// The pages could not be asked without waiting; a heap was refused; a
/// placement was refused (the caller then makes the copy on its own).
const BUSY: usize = 5;
const NO_HEAP: usize = 6;
const REFUSED: usize = 7;
/// Placed alias-pool textures discard-initialised (`XIAOHU_ALIAS_INIT`).
const INITIALISED: usize = 8;
/// Placed alias-pool textures whose synthetic discard-init was skipped to avoid
/// clobbering an overlapping live member (`XIAOHU_ALIAS_INIT`).
const INIT_SKIPPED: usize = 9;
const COUNTS: usize = 10;
static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
/// Of the layout made last: members, the bytes of a host copy each, the
/// heaps' bytes.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The title made `object`, of host description `desc`, at `[address,
/// end)` (a buffer's: its bytes on 64 KiB): a member, if the address is in
/// the pool.
/// `casts`: the formats a texture's host copy is made castable to.
pub(crate) fn member(object: usize, address: usize, end: usize, desc: D3D12_RESOURCE_DESC, casts: Box<[u32]>) {
    if crate::regions::pool_range_of(address).is_none() {
        return;
    }
    state().get_or_insert_with(State::default).members.insert(address, Member { object, end, desc, casts });
}

/// `object` at `address` ended.
pub(crate) fn gone(object: usize, address: usize) {
    let mut g = state();
    let Some(s) = g.as_mut() else { return };
    if s.members.get(&address).is_some_and(|m| m.object == object) {
        s.members.remove(&address);
    }
}

/// Where the host copy of the texture at `address`, of host description
/// `desc`, is placed: the heap and its byte span (including pool id, heap
/// index, offset, and size). `None`: it is made with memory of its own.
pub(crate) fn texture(address: usize, desc: &D3D12_RESOURCE_DESC) -> Option<(ID3D12Heap, PoolSpan)> {
    let found = place(address, desc);
    if found.is_some() {
        COUNT[PLACED_TEXTURES].fetch_add(1, Relaxed);
    }
    found
}

/// As [`texture`], for the host copy of the buffer at `address` of `size`
/// bytes (on 64 KiB).
pub(crate) fn buffer(address: usize, size: u64) -> Option<(ID3D12Heap, u64, u64)> {
    let found = place(address, &buffer_desc(size)).map(|(heap, span)| (heap, span.offset, span.pool_id));
    if found.is_some() {
        COUNT[PLACED_BUFFERS].fetch_add(1, Relaxed);
    }
    found
}

/// A placement the host refused: the caller made the copy on its own.
pub(crate) fn refused() {
    COUNT[REFUSED].fetch_add(1, Relaxed);
}

/// The private data under which a placed resource holds its heap ([`hold`]).
// {8E0B2F64-6C1D-4E57-9A33-51D0C7A4E2B9}
const KEY: windows::core::GUID = windows::core::GUID::from_u128(0x8e0b2f64_6c1d_4e57_9a33_51d0c7a4e2b9);

/// Whether host resource `resource` was placed in a pool's heap ([`hold`]):
/// its memory is other members' too, so what it held before the title took
/// it into use again is not what it was left with.
pub(crate) fn pooled(resource: &ID3D12Resource) -> bool {
    let mut size = 0u32;
    // SAFETY: a plain query on a live object; no data is asked for, only its size.
    let asked = unsafe { resource.GetPrivateData(&KEY, &mut size, None) };
    held(&asked, size)
}

/// The address of the heap `resource` was made to hold ([`hold`]), if any:
/// to compare with heaps held meanwhile ([`replaced_due`]).
pub(crate) fn heap_of(resource: &ID3D12Resource) -> Option<usize> {
    let mut raw: *mut std::ffi::c_void = std::ptr::null_mut();
    let mut size = size_of_val(&raw) as u32;
    // SAFETY: a plain query on a live object, into a place of the size given
    // for the one pointer `hold` keeps there.
    unsafe { resource.GetPrivateData(&KEY, &mut size, Some((&raw mut raw).cast())) }.ok()?;
    if raw.is_null() {
        return None;
    }
    // SAFETY: the host took a reference for the caller with the pointer it
    // gave; it ends here.
    drop(unsafe { <ID3D12Heap as windows::core::Interface>::from_raw(raw) });
    Some(raw as usize)
}

/// The heaps, by address, of the layouts the title has replaced whose slots
/// are to be looked for at time `now` ([`Replaced`]); `None`, at the cost of
/// three loads, while there are none. They stay until [`replaced_looked`]:
/// both are called under the submission lock alone.
pub(crate) fn replaced_due(now: u64) -> Option<Vec<usize>> {
    // A placement of the pool is seen here before anything is placed in it:
    // the old heaps can go before the new ones are made.
    let placement = crate::regions::pool_placements();
    if OLDEST.load(Relaxed) >= placement && DUE.load(Relaxed) > now {
        return None;
    }
    let (dropped_ids, ended, heaps) = {
        let mut g = state();
        let s = g.as_mut()?;
        let dropped_ids = s.replace(placement, &crate::regions::pool_ranges());
        let ended = s.ended(left);
        s.publish();
        (
            dropped_ids,
            ended,
            s.replaced.iter().filter(|r| r.due <= now).flat_map(|r| r.heaps.iter().map(raw)).collect::<Vec<_>>(),
        )
    };
    for id in dropped_ids {
        enqueue_retire(id);
    }
    ended.into_iter().for_each(Ended::say);
    (!heaps.is_empty()).then_some(heaps)
}

/// The slots that showed resources in `heaps` ([`replaced_due`]'s at `now`)
/// were looked for, and as many as `slots` has for each let go of them. A
/// layout's heaps are let go here with the last resource in them, or after
/// [`LOOKS`] looks: what is placed in them then holds them, as before.
pub(crate) fn replaced_looked(now: u64, heaps: &[usize], slots: &[usize]) {
    let of = |r: &Replaced| {
        let theirs = |heap: usize| r.heaps.iter().any(|own| raw(own) == heap);
        heaps.iter().zip(slots).filter(|&(&heap, _)| theirs(heap)).map(|(_, &n)| n).reduce(|a, b| a + b)
    };
    let ended = {
        let mut g = state();
        let Some(s) = g.as_mut() else { return };
        let ended = s.looked(now, of, left);
        s.publish();
        ended
    };
    ended.into_iter().for_each(Ended::say);
}

fn raw(heap: &ID3D12Heap) -> usize {
    windows::core::Interface::as_raw(heap) as usize
}

/// How many resources are placed in the heaps of `layout`: each holds its
/// heap once ([`hold`]), beside the reference the layout has. (A heap
/// [`place`] gave for a resource not made yet counts as one too.)
fn left(layout: &Replaced) -> usize {
    layout.heaps.iter().map(|heap| crate::host::references(heap).saturating_sub(1) as usize).sum()
}

impl Ended {
    /// Lets the layout's heaps go and says so: the line that tells whether
    /// view slots were what kept them.
    fn say(self) {
        let Replaced { placement, heaps, slots, looks, .. } = self.layout;
        // SAFETY: plain queries of live heaps.
        let bytes: u64 = heaps.iter().map(|heap| unsafe { heap.GetDesc() }.SizeInBytes).sum();
        drop(heaps);
        tracing::info!(
            "alias pool: the title replaced its placement {placement}, {} MB shared: {slots} view slots let go of what they \
             showed there in {looks} look(s), {} resources are still placed in it: {}",
            bytes >> 20,
            self.left,
            if self.left == 0 { "freed" } else { "not freed, they hold it; not looked at again" },
        );
    }
}

/// Whether a size query of private data ([`pooled`]) found some: the runtime
/// answers it with S_OK and the size; an answer of DXGI_ERROR_MORE_DATA (the
/// contract of a buffer too small) with a size is taken as found too, so the
/// answer does not hang on which of the two a runtime gives.
fn held(asked: &windows::core::Result<()>, size: u32) -> bool {
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_MORE_DATA;
    size != 0 && asked.as_ref().map_or_else(|e| e.code() == DXGI_ERROR_MORE_DATA, |()| true)
}

#[cfg(test)]
mod held_tests {
    use super::held;
    use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_MORE_DATA, DXGI_ERROR_NOT_FOUND};

    /// A size query that found data says so by either answer, with a size; none
    /// found (DXGI_ERROR_NOT_FOUND, or no size) is not held.
    #[test]
    fn found_by_either_answer_with_a_size() {
        assert!(held(&Ok(()), 8));
        assert!(held(&Err(DXGI_ERROR_MORE_DATA.into()), 8));
        assert!(!held(&Ok(()), 0));
        assert!(!held(&Err(DXGI_ERROR_MORE_DATA.into()), 0));
        assert!(!held(&Err(DXGI_ERROR_NOT_FOUND.into()), 0));
        assert!(!held(&Err(DXGI_ERROR_NOT_FOUND.into()), 8));
    }
}

#[cfg(test)]
mod replaced_tests {
    use super::*;

    const POOL: (usize, usize) = (0x1000_0000, 0x2000_0000);
    const ELSEWHERE: (usize, usize) = (0x5000_0000, 0x6000_0000);

    /// A state with a layout per (range, placement); no heaps.
    fn laid_out(layouts: &[((usize, usize), u64)]) -> State {
        let layout = |&(range, placement): &_| Layout { id: 0, range, placement, heaps: Vec::new(), places: HashMap::new() };
        State { layouts: layouts.iter().map(layout).collect(), ..Default::default() }
    }

    fn placements(s: &State) -> (Vec<u64>, Vec<u64>) {
        (s.layouts.iter().map(|l| l.placement).collect(), s.replaced.iter().map(|r| r.placement).collect())
    }

    /// The same range placed again replaces the layout it had; a thread
    /// that comes late with the placement before does not replace the new one.
    #[test]
    fn a_placement_of_the_same_range_replaces_the_layout_before_it() {
        let mut s = laid_out(&[(POOL, 1)]);
        s.replace(1, &[POOL]);
        assert_eq!(placements(&s), (vec![1], vec![]));
        s.replace(2, &[POOL]);
        assert_eq!(placements(&s), (vec![], vec![1]));

        let mut s = laid_out(&[(POOL, 2)]);
        s.replace(1, &[POOL]);
        assert_eq!(placements(&s), (vec![2], vec![]));
        // A reservation the title freed.
        s.replace(2, &[ELSEWHERE]);
        assert_eq!(placements(&s), (vec![], vec![2]));
    }

    /// A replaced layout stays until nothing is placed in its heaps,
    /// whatever becomes of another.
    #[test]
    fn a_replaced_layout_stays_until_nothing_is_placed_in_it() {
        let mut s = laid_out(&[(POOL, 1), (POOL, 2)]);
        s.replace(3, &[POOL]);
        let held = |r: &Replaced| if r.placement == 1 { 3 } else { 0 };
        let ended = s.ended(held);
        assert_eq!(ended.iter().map(|e| (e.layout.placement, e.left)).collect::<Vec<_>>(), [(2, 0)]);
        assert_eq!(placements(&s).1, [1]);

        // Its slots let go of two resources; the third is still there.
        assert!(s.looked(500, |_| Some(2), |_| 1).is_empty());
        assert_eq!((s.replaced[0].slots, s.replaced[0].looks, s.replaced[0].due), (2, 1, 500 + LOOK_AGAIN_MS));
        let ended = s.looked(1500, |_| Some(1), |_| 0);
        assert_eq!(ended.iter().map(|e| (e.left, e.layout.slots, e.layout.looks)).collect::<Vec<_>>(), [(0, 3, 2)]);
        assert_eq!(placements(&s).1, []);
    }

    /// What goes on holding a heap is looked for a number of times, ever
    /// further apart, and the layout is then let go with it; a look for
    /// another layout's slots does not count.
    #[test]
    fn looks_for_a_layout_still_in_use_end() {
        let mut s = laid_out(&[(POOL, 1), (POOL, 2)]);
        s.replace(3, &[POOL]);
        let of_first = |r: &Replaced| (r.placement == 1).then_some(0);
        let mut now = 0;
        for look in 1..LOOKS {
            assert!(s.looked(now, of_first, |_| 1).is_empty(), "look {look}");
            assert_eq!(s.replaced[0].due, now + look * LOOK_AGAIN_MS);
            now = s.replaced[0].due;
        }
        assert_eq!(now, 45_000);
        let ended = s.looked(now, of_first, |_| 1);
        assert_eq!(ended.iter().map(|e| (e.layout.placement, e.layout.looks, e.left)).collect::<Vec<_>>(), [(1, LOOKS, 1)]);
        assert_eq!(placements(&s).1, [2]);
        assert_eq!((s.replaced[0].looks, s.replaced[0].due), (0, 0));
    }
}

/// `resource`, placed in `heap`, holds it until the host destroys it.
/// `false` where it cannot be made to (said once): the caller lets the
/// resource go and makes the copy on its own.
pub(crate) fn hold(resource: &ID3D12Resource, heap: &ID3D12Heap) -> bool {
    // SAFETY: a plain call on a live object; the host takes a reference of
    // its own to the heap and releases it when it destroys the resource.
    match unsafe { resource.SetPrivateDataInterface(&KEY, heap) } {
        Ok(()) => true,
        Err(e) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(error = %e, "alias pool: a resource placed in its heap could not be made to hold the heap: made on its own (said once)"));
            false
        }
    }
}

/// As [`hold`], and also tags `resource` with its alias-pool `pool_id` so
/// retired-pool cleanup can identify stale `HostHeap::kept` descriptor slots
/// directly on the live COM object without ABA on raw pointers.
pub(crate) fn hold_in_pool(resource: &ID3D12Resource, heap: &ID3D12Heap, pool_id: u64) -> bool {
    if !hold(resource, heap) {
        return false;
    }
    let bytes = pool_id.to_le_bytes();
    // SAFETY: plain 8-byte private data copy onto a live D3D12 resource.
    if let Err(e) = unsafe { resource.SetPrivateData(&POOL_ID_KEY, bytes.len() as u32, Some(bytes.as_ptr().cast())) } {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(error = %e, "alias pool: could not tag placed resource with pool id (said once)"));
    }
    true
}

/// Returns the alias-pool layout id of `resource` if it was placed in a
/// `poolheap` alias pool via [`hold_in_pool`]; `None` for committed resources,
/// streamed textures, and `ownedslab` buffers.
pub(crate) fn resource_pool_id(resource: &ID3D12Resource) -> Option<u64> {
    let mut bytes = [0u8; 8];
    let mut size = bytes.len() as u32;
    // SAFETY: plain private-data query into an 8-byte stack buffer on a live resource.
    let ok = unsafe { resource.GetPrivateData(&POOL_ID_KEY, &mut size, Some(bytes.as_mut_ptr().cast())) };
    (ok.is_ok() && size as usize == bytes.len()).then(|| u64::from_le_bytes(bytes))
}

/// The description of a host buffer of `size` bytes, as
/// `Host::uav_buffer_from` makes it.
pub(crate) fn buffer_desc(size: u64) -> D3D12_RESOURCE_DESC {
    use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_TEXTURE_LAYOUT_ROW_MAJOR};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    }
}

fn same(a: &D3D12_RESOURCE_DESC, b: &D3D12_RESOURCE_DESC) -> bool {
    (a.Dimension, a.Width, a.Height, a.DepthOrArraySize, a.MipLevels, a.Format, a.SampleDesc.Count, a.SampleDesc.Quality, a.Flags)
        == (b.Dimension, b.Width, b.Height, b.DepthOrArraySize, b.MipLevels, b.Format, b.SampleDesc.Count, b.SampleDesc.Quality, b.Flags)
}

fn place(address: usize, desc: &D3D12_RESOURCE_DESC) -> Option<(ID3D12Heap, PoolSpan)> {
    let range = crate::regions::pool_range_of(address)?;
    if !crate::cardmem::share_pool() && !crate::cardmem::may_share_by_need() {
        return None;
    }
    let placement = crate::regions::pool_placements();
    let mut dropped_ids: Vec<u64> = Vec::new();
    let result = {
        let mut g = state();
        let Some(s) = g.as_mut() else {
            return None;
        };
        if !s.layouts.iter().any(|l| l.range == range && l.placement == placement) {
            // The layouts of placements before this one, and of reservations the
            // title freed, are replaced: a submission has their heaps let go and
            // retired-pool descriptor cleanup clears stale slots.
            let live = crate::regions::pool_ranges();
            dropped_ids = s.replace(placement, &live);
            s.publish();
            s.refused.retain(|r| r.2 == placement && live.contains(&(r.0, r.1)));
            LAST_CHECKED_PLACEMENT.store(placement, Relaxed);
            if s.refused.contains(&(range.0, range.1, placement)) {
                None
            } else {
                match lay_out(&s.members, range, placement) {
                    Ok(layout) => {
                        s.layouts.push(layout);
                        s.publish();
                        let layout = s.layouts.iter().find(|l| l.range == range && l.placement == placement);
                        layout.and_then(|layout| match layout.places.get(&address) {
                            None => {
                                COUNT[LATE].fetch_add(1, Relaxed);
                                None
                            }
                            Some(place) if !same(&place.desc, desc) => {
                                COUNT[UNLIKE].fetch_add(1, Relaxed);
                                None
                            }
                            Some(place) => Some((
                                layout.heaps[place.heap].clone(),
                                PoolSpan {
                                    pool_id: layout.id,
                                    heap: place.heap,
                                    offset: place.offset,
                                    size: place.size,
                                    has_overlap: place.has_overlap,
                                },
                            )),
                        })
                    }
                    Err(Why::Busy) => {
                        COUNT[BUSY].fetch_add(1, Relaxed);
                        None
                    }
                    Err(why @ (Why::NoHeap | Why::Room)) => {
                        COUNT[NO_HEAP].fetch_add(u64::from(matches!(why, Why::NoHeap)), Relaxed);
                        s.refused.push((range.0, range.1, placement));
                        None
                    }
                }
            }
        } else {
            let layout = s.layouts.iter().find(|l| l.range == range && l.placement == placement);
            layout.and_then(|layout| match layout.places.get(&address) {
                None => {
                    COUNT[LATE].fetch_add(1, Relaxed);
                    None
                }
                Some(place) if !same(&place.desc, desc) => {
                    COUNT[UNLIKE].fetch_add(1, Relaxed);
                    None
                }
                Some(place) => Some((
                    layout.heaps[place.heap].clone(),
                    PoolSpan {
                        pool_id: layout.id,
                        heap: place.heap,
                        offset: place.offset,
                        size: place.size,
                        has_overlap: place.has_overlap,
                    },
                )),
            })
        }
    };
    for id in dropped_ids {
        enqueue_retire(id);
    }
    result
}

enum Why {
    Busy,
    NoHeap,
    /// The card has room for a host copy each (sharing by need,
    /// `crate::cardmem::share_pool_of`, not called for).
    Room,
}

/// Which heap a resource of `desc` goes in on a host whose heaps hold one
/// kind: targets, other textures, buffers.
fn kind(desc: &D3D12_RESOURCE_DESC) -> usize {
    if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        2
    } else if (desc.Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)).0 != 0 {
        0
    } else {
        1
    }
}

/// The layout of reservation `range`, the pool's `placement`th, for
/// `members` (module comment).
fn lay_out(members: &BTreeMap<usize, Member>, range: (usize, usize), placement: u64) -> Result<Layout, Why> {
    let host = crate::host::host().ok_or(Why::NoHeap)?;
    let pages = crate::regions::pool_pages(range.0, range.1).ok_or(Why::Busy)?;
    // (The pages come in address order.)
    let under = |from: usize, to: usize| {
        let first = pages.partition_point(|p| p.0 < from & !(PAGE - 1));
        pages[first..].iter().take_while(move |p| p.0 < to).map(|p| p.1)
    };
    struct One {
        address: usize,
        desc: D3D12_RESOURCE_DESC,
        size: u64,
        alignment: u64,
        heap: usize,
    }
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    // SAFETY: a plain query into a structure of the size given.
    let one_heap = unsafe {
        host.device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS,
            (&raw mut options).cast(),
            size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS>() as u32,
        )
    }
    .is_ok()
        && options.ResourceHeapTier.0 >= D3D12_RESOURCE_HEAP_TIER_2.0;
    let mut ones: Vec<One> = Vec::new();
    let mut by_page: HashMap<[usize; 2], Vec<usize>> = HashMap::new();
    for (&address, m) in members.range(range.0..range.1) {
        // One the title gave no pages has no memory of the pool's.
        let idx = ones.len();
        let mut any = false;
        for page in under(address, m.end) {
            let entry = by_page.entry(page).or_default();
            if entry.last().copied() != Some(idx) {
                entry.push(idx);
            }
            any = true;
        }
        if !any {
            continue;
        }
        let (size, alignment) = if m.desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
            (m.desc.Width.next_multiple_of(PAGE as u64), PAGE as u64)
        } else {
            // SAFETY: a plain query on a live device.
            let info = unsafe { host.device.GetResourceAllocationInfo(0, &[m.desc]) };
            if info.SizeInBytes == u64::MAX || info.Alignment == 0 {
                by_page.values_mut().for_each(|v| v.retain(|&i| i != idx));
                continue;
            }
            // What it takes made castable, where the host says: no less
            // than that.
            let castable = castable_info(host, &m.desc, &m.casts);
            (
                info.SizeInBytes.max(castable.map_or(0, |c| c.0)),
                info.Alignment.max(castable.map_or(0, |c| c.1)).max(PAGE as u64),
            )
        };
        ones.push(One { address, desc: m.desc, size, alignment, heap: if one_heap { 0 } else { kind(&m.desc) } });
    }
    // Whether this placement shares at all, decided once for it before any
    // host copy of it is made (`crate::cardmem::share_pool_of`): by the card
    // as before, or, with `XIAOHU_ALIAS_SHARE_BY_NEED=1`, by what its
    // members come to. The budget is read once, so the line states the
    // figure the decision was made on.
    let own_each: u64 = ones.iter().map(|o| o.size).sum();
    let budget = crate::cardmem::figures().map(|f| f.budget);
    let Some(why) = crate::cardmem::share_pool_of(own_each, budget) else {
        tracing::info!(
            "alias pool: {} members, {} MB with memory of their own each ({}% of the card's budget of {} MB): not \
             shared, the card has room for it",
            ones.len(),
            own_each >> 20,
            (u128::from(own_each) * 100).checked_div(u128::from(budget.unwrap_or(0))).unwrap_or(0),
            budget.unwrap_or(0) >> 20,
        );
        return Err(Why::Room);
    };
    // Sharing that only a placement's need turned on never overlaps members
    // in part: the strict all-pages rule, whatever its own switch says.
    let strict = crate::perf_flags::alias_share_strict() || crate::cardmem::shares_by_need_only();
    let min = if strict { 1.0 } else { 0.0 };
    let ShareAnalysis { shares, own_pages, common, mut partial } =
        compute_share_matrix(ones.len(), &by_page, min);
    if tracing::enabled!(tracing::Level::DEBUG) && !partial.is_empty() {
        partial.sort_by(|a, b| a.0.total_cmp(&b.0));
        let describe = |i: usize| {
            let d = &ones[i].desc;
            format!(
                "{:#x} {}x{} f{} mips {} ({} pages, {} KB)",
                ones[i].address,
                d.Width,
                d.Height,
                d.Format.0,
                d.MipLevels,
                own_pages[i],
                ones[i].size >> 10
            )
        };
        let mut by_tenth = [0u32; 10];
        for &(part, ..) in &partial {
            by_tenth[((part * 10.0) as usize).min(9)] += 1;
        }
        tracing::debug!(
            "alias pool: pairs shared in part by tenths of the smaller member's pages (0-10%, ..., 90-100%): {by_tenth:?}"
        );
        for &(part, i, j, n) in partial
            .iter()
            .filter(|p| ones[p.1].desc.MipLevels > 1 || ones[p.2].desc.MipLevels > 1)
            .take(200)
        {
            tracing::debug!(
                "alias pool: partial page-sharing pair: {} pages of smaller member, {:.0}% ({}): {} and {}",
                n,
                part * 100.0,
                if part >= min { "overlapping" } else { "disjoint" },
                describe(i),
                describe(j)
            );
        }
        tracing::debug!(
            "alias pool: {} partial pairs out of {} sharing pairs; strict={}",
            partial.len(),
            common.len(),
            strict
        );
    }
    // Largest first, each at the lowest offset (0, or the end of one
    // placed) where everything placed that it would overlap meets the
    // required shared-page fraction.
    let heaps_n = if one_heap { 1 } else { 3 };
    let slots: Vec<PackItem> = ones
        .iter()
        .map(|o| PackItem { address: o.address, size: o.size, alignment: o.alignment, heap: o.heap })
        .collect();
    let is_texture: Vec<bool> = ones
        .iter()
        .map(|o| o.desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER)
        .collect();
    let (offsets, placed) = pack_members(&slots, &shares, heaps_n);
    let member_overlaps = compute_member_overlaps(&slots, &offsets);
    let (tex_total, tex_sharing) = count_sharing_textures(&slots, &is_texture, &offsets);
    if tracing::enabled!(tracing::Level::DEBUG) {
        let total_top = |placed: &[Vec<(u64, u64, usize)>]| -> u64 {
            placed.iter().map(|t| t.iter().map(|p| p.1).max().unwrap_or(0)).sum()
        };
        let mut summary = Vec::new();
        for limit in [0.0, 0.05, 0.1, 0.25, 0.5, 0.75, 0.9, 1.0] {
            let s = build_shares_from_common(ones.len(), &own_pages, &common, limit);
            summary.push(format!("{limit}: {} MB", total_top(&pack_members(&slots, &s, heaps_n).1) >> 20));
        }
        tracing::debug!("alias pool: heap size by share-fraction threshold: {}", summary.join(", "));
    }
    let flags: [D3D12_HEAP_FLAGS; 3] = if one_heap {
        [D3D12_HEAP_FLAG_NONE; 3]
    } else {
        [D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS]
    };
    let id = NEXT_POOL_ID.fetch_add(1, Relaxed);
    let pool_live = PoolLive::new();
    let mut heaps: Vec<ID3D12Heap> = Vec::new();
    let mut held = 0u64;
    for (n, there) in placed.iter().enumerate() {
        let top = there.iter().map(|p| p.1).max().unwrap_or(0).max(PAGE as u64).next_multiple_of(PAGE as u64);
        let alignment = there.iter().map(|p| ones[p.2].alignment).max().unwrap_or(PAGE as u64);
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: top.next_multiple_of(alignment),
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: alignment,
            Flags: flags[n],
        };
        let mut heap: Option<ID3D12Heap> = None;
        let _hitch = crate::hitch::alloc(crate::hitch::AllocKind::HeapGrow);
        // SAFETY: plain creation.
        let made = unsafe { host.device.CreateHeap(&desc, &mut heap) };
        drop(_hitch);
        let Some(heap) = made.as_ref().ok().and(heap) else {
            tracing::warn!(
                error = ?made.err(),
                bytes = desc.SizeInBytes,
                "alias pool: no heap for its host copies: each gets memory of its own"
            );
            return Err(Why::NoHeap);
        };
        if crate::residency::alias_pool() {
            crate::residency::set_heap(&host.device, &heap, crate::residency::Priority::Critical);
        }
        crate::hostmem::heap(crate::hostmem::Pool::AliasPool, &heap);
        track_heap(&heap, desc.SizeInBytes, Arc::clone(&pool_live));
        crate::host::name(&heap, || format!("the alias pool {:#x}+{:#x}, heap {n}", range.0, range.1 - range.0));
        held += desc.SizeInBytes;
        heaps.push(heap);
    }
    let own: u64 = ones.iter().map(|o| o.size).sum();
    COUNT[LAID_OUT].fetch_add(1, Relaxed);
    LAST[0].store(ones.len() as u64, Relaxed);
    LAST[1].store(own, Relaxed);
    LAST[2].store(held, Relaxed);
    tracing::info!(
        "alias pool: {:#x}+{:#x} (pool #{id}) laid out on the host: {} members of {} with pages under them, {} MB with \
         memory of its own each, {} MB in {} heap(s), strict={} ({}/{} pool textures sharing heap memory), shared {why}",
        range.0,
        range.1 - range.0,
        ones.len(),
        members.range(range.0..range.1).count(),
        own >> 20,
        held >> 20,
        heaps.len(),
        strict,
        tex_sharing,
        tex_total,
    );
    static LOGGED_SHARE_ONCE: std::sync::Once = std::sync::Once::new();
    LOGGED_SHARE_ONCE.call_once(|| {
        tracing::info!(
            strict,
            textures = tex_total,
            sharing_textures = tex_sharing,
            disjoint_textures = tex_total.saturating_sub(tex_sharing),
            sharing_pairs = common.len(),
            partial_pairs = partial.len(),
            own_mb = own >> 20,
            heap_mb = held >> 20,
            heaps = heaps.len(),
            "alias pool: texture sharing summary (XIAOHU_ALIAS_SHARE_STRICT)"
        );
    });
    let places = ones
        .iter()
        .enumerate()
        .map(|(i, o)| {
            (
                o.address,
                Place {
                    heap: o.heap,
                    offset: offsets[i],
                    size: o.size,
                    has_overlap: member_overlaps[i],
                    desc: o.desc,
                },
            )
        })
        .collect();
    Ok(Layout { id, range, placement, heaps, places })
}

struct ShareAnalysis {
    shares: Vec<Vec<bool>>,
    own_pages: Vec<u32>,
    common: HashMap<(usize, usize), u32>,
    partial: Vec<(f64, usize, usize, u32)>,
}

/// Computes which pairs of alias-pool members may overlap in a host heap.
///
/// Two members may overlap only when the title has them share at least `min`
/// (in `0.0..=1.0`: `0.0` = any shared page, `1.0` = all of the smaller
/// member's physical pages under `XIAOHU_ALIAS_SHARE_STRICT`).
fn compute_share_matrix(
    count: usize,
    by_page: &HashMap<[usize; 2], Vec<usize>>,
    min: f64,
) -> ShareAnalysis {
    let mut own_pages = vec![0u32; count];
    let mut common: HashMap<(usize, usize), u32> = HashMap::new();
    for there in by_page.values() {
        for &i in there {
            own_pages[i] += 1;
            for &j in there {
                if i < j {
                    *common.entry((i, j)).or_default() += 1;
                }
            }
        }
    }
    let shares = build_shares_from_common(count, &own_pages, &common, min);
    let mut partial = Vec::new();
    for (&(i, j), &n) in &common {
        let small = own_pages[i].min(own_pages[j]).max(1);
        let part = f64::from(n) / f64::from(small);
        if part < 1.0 {
            partial.push((part, i, j, n));
        }
    }
    ShareAnalysis { shares, own_pages, common, partial }
}

fn build_shares_from_common(
    count: usize,
    own_pages: &[u32],
    common: &HashMap<(usize, usize), u32>,
    min: f64,
) -> Vec<Vec<bool>> {
    let mut shares = vec![vec![false; count]; count];
    for (&(i, j), &n) in common {
        let small = own_pages[i].min(own_pages[j]).max(1);
        let part = f64::from(n) / f64::from(small);
        if part >= min {
            shares[i][j] = true;
            shares[j][i] = true;
        }
    }
    shares
}

struct PackItem {
    address: usize,
    size: u64,
    alignment: u64,
    heap: usize,
}

fn pack_members(
    items: &[PackItem],
    shares: &[Vec<bool>],
    heaps_n: usize,
) -> (Vec<u64>, Vec<Vec<(u64, u64, usize)>>) {
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_key(|&i| (std::cmp::Reverse(items[i].size), items[i].address));
    let mut placed: Vec<Vec<(u64, u64, usize)>> = vec![Vec::new(); heaps_n];
    let mut ends: Vec<Vec<u64>> = vec![vec![0]; heaps_n];
    let mut offsets = vec![0u64; items.len()];
    for &i in &order {
        let item = &items[i];
        let there = &mut placed[item.heap];
        let at = ends[item.heap]
            .iter()
            .map(|&end| end.next_multiple_of(item.alignment))
            .find(|&at| there.iter().all(|&(from, to, j)| to <= at || from >= at + item.size || shares[i][j]))
            .unwrap_or(0);
        offsets[i] = at;
        there.push((at, at + item.size, i));
        let end = at + item.size;
        let ends = &mut ends[item.heap];
        if let Err(spot) = ends.binary_search(&end) {
            ends.insert(spot, end);
        }
    }
    (offsets, placed)
}

/// Returns per-member flags indicating whether member `i`'s packed byte range
/// `[offsets[i], offsets[i] + items[i].size)` overlaps at least one other member
/// in the same heap.
fn compute_member_overlaps(items: &[PackItem], offsets: &[u64]) -> Vec<bool> {
    (0..items.len())
        .map(|i| {
            if items[i].size == 0 {
                return false;
            }
            let a_start = offsets[i];
            let a_end = a_start.saturating_add(items[i].size);
            (0..items.len()).any(|j| {
                j != i
                    && items[j].heap == items[i].heap
                    && items[j].size > 0
                    && a_start < offsets[j].saturating_add(items[j].size)
                    && offsets[j] < a_end
            })
        })
        .collect()
}

/// Returns `(textures_total, textures_sharing)` for the packed alias-pool layout:
/// a texture counts as sharing if its placed heap byte range overlaps at least
/// one other member in the same heap.
fn count_sharing_textures(items: &[PackItem], is_texture: &[bool], offsets: &[u64]) -> (usize, usize) {
    let overlaps = compute_member_overlaps(items, offsets);
    let mut total = 0usize;
    let mut sharing = 0usize;
    for i in 0..items.len() {
        if !is_texture[i] {
            continue;
        }
        total += 1;
        if overlaps[i] {
            sharing += 1;
        }
    }
    (total, sharing)
}

/// The size and alignment of a texture of `desc` made castable to `casts`,
/// where there are any and the host has the call that says.
pub(crate) fn castable_info(host: &crate::host::Host, desc: &D3D12_RESOURCE_DESC, casts: &[u32]) -> Option<(u64, u64)> {
    use windows::Win32::Graphics::Direct3D12::{D3D12_MIP_REGION, D3D12_RESOURCE_DESC1, ID3D12Device12};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
    use windows::core::Interface;
    if casts.is_empty() {
        return None;
    }
    let device: ID3D12Device12 = host.device.cast().ok()?;
    let desc1 = D3D12_RESOURCE_DESC1 {
        Dimension: desc.Dimension,
        Alignment: desc.Alignment,
        Width: desc.Width,
        Height: desc.Height,
        DepthOrArraySize: desc.DepthOrArraySize,
        MipLevels: desc.MipLevels,
        Format: desc.Format,
        SampleDesc: desc.SampleDesc,
        Layout: desc.Layout,
        Flags: desc.Flags,
        SamplerFeedbackMipRegion: D3D12_MIP_REGION::default(),
    };
    let formats: Vec<DXGI_FORMAT> = casts.iter().map(|&f| DXGI_FORMAT(f as i32)).collect();
    let (count, list) = (formats.len() as u32, formats.as_ptr());
    // SAFETY: one description, its one list of `count` formats.
    let info = unsafe { device.GetResourceAllocationInfo3(0, 1, &desc1, Some(&count), Some(&list), None) };
    (info.SizeInBytes != u64::MAX && info.Alignment != 0).then_some((info.SizeInBytes, info.Alignment))
}

/// The diagnostics report's line.
#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    let c: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].load(Relaxed));
    let members = state().as_ref().map_or(0, |s| s.members.len());
    tracing::debug!(
        "memory of the alias pool, shared on the host (on: {}, strict: {}, init: {}): {members} title objects in it now; \
         layouts made {}, the last of {} members, {} MB with memory of its own each, {} MB in its heaps; host copies \
         placed in a heap since the start: {} textures ({} discard-initialised, {} init-skipped), {} buffers; made with memory of their \
         own: {} not in the layout (made after it), {} of another description than laid out, {} whose placement the host \
         refused (each expected 0); layouts put off because the pages' table was busy {}, heaps refused {}",
        u8::from(crate::cardmem::share_pool()),
        u8::from(crate::perf_flags::alias_share_strict()),
        u8::from(crate::perf_flags::alias_init()),
        c[LAID_OUT],
        LAST[0].load(Relaxed),
        LAST[1].load(Relaxed) >> 20,
        LAST[2].load(Relaxed) >> 20,
        c[PLACED_TEXTURES],
        c[INITIALISED],
        c[INIT_SKIPPED],
        c[PLACED_BUFFERS],
        c[LATE],
        c[UNLIKE],
        c[REFUSED],
        c[BUSY],
        c[NO_HEAP],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_retire_env_defaults_on_and_disables_on_off_values() {
        assert!(parse_pool_retire_env(None));
        assert!(parse_pool_retire_env(Some("")));
        assert!(parse_pool_retire_env(Some("1")));
        assert!(parse_pool_retire_env(Some("on")));
        assert!(parse_pool_retire_env(Some("true")));
        assert!(!parse_pool_retire_env(Some("0")));
        assert!(!parse_pool_retire_env(Some("off")));
        assert!(!parse_pool_retire_env(Some("FALSE")));
        assert!(!parse_pool_retire_env(Some(" no ")));
    }

    #[test]
    fn retire_queue_waits_for_both_frame_settle_and_gpu_fence() {
        let mut q = RetireQueue::default();
        q.push(1, 100);
        // Duplicate push is ignored (does not reset frame timer).
        q.push(1, 150);

        let mut armed: Vec<Arc<AtomicBool>> = Vec::new();
        // Before POOL_RETIRE_FRAMES have elapsed: neither armed nor ready.
        assert!(q.poll(100, |d| armed.push(d)).is_empty());
        assert!(armed.is_empty());
        assert!(q.poll(101, |d| armed.push(d)).is_empty());
        assert!(armed.is_empty());

        // At retire_frame + POOL_RETIRE_FRAMES: fence token is armed, still not ready.
        assert!(q.poll(100 + POOL_RETIRE_FRAMES, |d| armed.push(d)).is_empty());
        assert_eq!(armed.len(), 1);
        assert!(!q.is_empty());

        // While GPU fence has not signaled: stays waiting, does not re-arm.
        assert!(q.poll(105, |d| armed.push(d)).is_empty());
        assert_eq!(armed.len(), 1);

        // Once PoolFenceToken drops (in host::bury after GPU completion): ready!
        drop(PoolFenceToken { done: armed.pop().unwrap() });
        assert_eq!(q.poll(105, |d| armed.push(d)), vec![1]);
        assert!(q.is_empty());
    }

    #[test]
    fn retire_queue_handles_multiple_overlapping_resets_independently() {
        let mut q = RetireQueue::default();
        q.push(10, 50);
        q.push(11, 51);
        q.push(12, 53);

        let mut tokens: Vec<(u64, Arc<AtomicBool>)> = Vec::new();
        // Frame 52: only pool 10 arms.
        let mut arm_id = 10;
        assert!(q.poll(52, |d| {
            tokens.push((arm_id, d));
            arm_id += 1;
        }).is_empty());
        assert_eq!(tokens.len(), 1);

        // Frame 53: pool 11 arms while pool 10 still waits on its fence.
        assert!(q.poll(53, |d| tokens.push((11, d))).is_empty());
        assert_eq!(tokens.len(), 2);

        // Pool 10 finishes GPU fence -> drained; 11 and 12 remain pending.
        tokens[0].1.store(true, Ordering::Release);
        assert_eq!(q.poll(54, |d| tokens.push((12, d))), vec![10]);
        assert_eq!(tokens.len(), 2); // 12 is not frame-settled until frame 55

        // Frame 55: pool 12 arms, and if GPU is immediately idle it drains right away.
        tokens[1].1.store(true, Ordering::Release);
        let mut ready = q.poll(55, |d| d.store(true, Ordering::Release));
        ready.sort_unstable();
        assert_eq!(ready, vec![11, 12]);
        assert!(q.is_empty());
    }

    #[test]
    fn partial_page_sharing_stays_disjoint_under_strict_and_overlaps_when_legacy() {
        // Member 0: 4 pages [p0, p1, p2, p3]
        // Member 1: 4 pages [p1, p2, p3, p4] -> shares 3/4 (75%) with member 0
        // Member 2: 2 pages [p0, p1]         -> shares 2/2 (100% of smaller) with member 0,
        //                                       and 1/2 (50% of smaller) with member 1
        let mut by_page: HashMap<[usize; 2], Vec<usize>> = HashMap::new();
        by_page.insert([0, 0], vec![0, 2]);
        by_page.insert([0, 1], vec![0, 1, 2]);
        by_page.insert([0, 2], vec![0, 1]);
        by_page.insert([0, 3], vec![0, 1]);
        by_page.insert([0, 4], vec![1]);

        let strict = compute_share_matrix(3, &by_page, 1.0);
        assert_eq!(strict.own_pages, vec![4, 4, 2]);
        assert!(!strict.shares[0][1]);
        assert!(!strict.shares[1][0]);
        assert!(strict.shares[0][2]);
        assert!(strict.shares[2][0]);
        assert!(!strict.shares[1][2]);
        assert!(!strict.shares[2][1]);
        assert_eq!(strict.partial.len(), 2);

        let items = vec![
            PackItem { address: 0x1000, size: 4 * PAGE as u64, alignment: PAGE as u64, heap: 0 },
            PackItem { address: 0x2000, size: 4 * PAGE as u64, alignment: PAGE as u64, heap: 0 },
            PackItem { address: 0x3000, size: 2 * PAGE as u64, alignment: PAGE as u64, heap: 0 },
        ];
        let is_tex = vec![true, true, true];
        let (offsets_strict, _) = pack_members(&items, &strict.shares, 1);
        assert_eq!(offsets_strict[0], 0);
        assert_eq!(offsets_strict[1], 4 * PAGE as u64);
        assert_eq!(offsets_strict[2], 0);
        // Member 0 and Member 2 overlap at [0..], while Member 1 is disjoint at [4*PAGE..].
        assert_eq!(compute_member_overlaps(&items, &offsets_strict), vec![true, false, true]);
        assert_eq!(count_sharing_textures(&items, &is_tex, &offsets_strict), (3, 2));

        // Legacy threshold min=0.0 lets any shared page overlap (all 3 share [0..]).
        let relaxed = compute_share_matrix(3, &by_page, 0.0);
        assert!(relaxed.shares[0][1]);
        assert!(relaxed.shares[1][2]);
        let (offsets_relaxed, _) = pack_members(&items, &relaxed.shares, 1);
        assert_eq!(offsets_relaxed, vec![0, 0, 0]);
        assert_eq!(compute_member_overlaps(&items, &offsets_relaxed), vec![true, true, true]);
        assert_eq!(count_sharing_textures(&items, &is_tex, &offsets_relaxed), (3, 3));
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct TestPending {
        raw: usize,
        layout: u32,
        span: PoolSpan,
        from_descriptor: bool,
        created_frame: u64,
    }

    impl PendingMeta for TestPending {
        fn raw(&self) -> usize {
            self.raw
        }
        fn layout(&self) -> u32 {
            self.layout
        }
        fn span(&self) -> PoolSpan {
            self.span
        }
        fn from_descriptor(&self) -> bool {
            self.from_descriptor
        }
        fn created_frame(&self) -> u64 {
            self.created_frame
        }
    }

    fn span(pool_id: u64, heap: usize, offset: u64, size: u64) -> PoolSpan {
        PoolSpan { pool_id, heap, offset, size, has_overlap: true }
    }

    fn disjoint_span(pool_id: u64, heap: usize, offset: u64, size: u64) -> PoolSpan {
        PoolSpan { pool_id, heap, offset, size, has_overlap: false }
    }

    fn usage(entries: &[(usize, PoolSpan)]) -> ListPoolUsage {
        let mut u = ListPoolUsage::default();
        for &(raw, sp) in entries {
            u.raws.insert(raw);
            u.spans.push((raw, sp));
        }
        u
    }

    #[test]
    fn pool_span_overlap_checks_pool_heap_and_byte_range() {
        let a = span(1, 0, 0, 4096);
        assert!(a.overlaps(span(1, 0, 2048, 4096)));
        assert!(!a.overlaps(span(1, 0, 4096, 4096))); // adjacent, not overlapping
        assert!(!a.overlaps(span(1, 1, 0, 4096))); // different heap
        assert!(!a.overlaps(span(2, 0, 0, 4096))); // different pool
        assert!(!a.overlaps(span(1, 0, 0, 0))); // zero size
    }

    #[test]
    fn plan_defers_future_frame_texture_overlapping_active_list() {
        // List 0 reads live texture A at [0, 4096).
        // Worker thread pre-created texture B overlapping A at [0, 2048) for a future list.
        let list_uses = vec![usage(&[(0xA, span(1, 0, 0, 4096))])];
        let b = TestPending {
            raw: 0xB,
            layout: crate::barriers::LAYOUT_COMMON,
            span: span(1, 0, 0, 2048),
            from_descriptor: false,
            created_frame: 10,
        };
        let plan = plan_pending_inits(vec![b.clone()], &list_uses, false, false, false, 10);
        assert!(plan.before_submission.is_empty());
        assert!(plan.before_list.is_empty());
        assert!(plan.skipped.is_empty());
        assert_eq!(plan.deferred, vec![b]);
    }

    #[test]
    fn plan_defers_worker_texture_during_same_frame_unrelated_submission() {
        // Disjoint worker texture (`has_overlap = false`) created during the same
        // frame: deferred on same frame, ages out into `before_submission` on next frame.
        let list_uses = vec![usage(&[(0xC, disjoint_span(1, 0, 8192, 4096))])];
        let b = TestPending {
            raw: 0xB,
            layout: crate::barriers::LAYOUT_COMMON,
            span: disjoint_span(1, 0, 0, 2048),
            from_descriptor: false,
            created_frame: 10,
        };
        let plan_same = plan_pending_inits(vec![b.clone()], &list_uses, false, false, false, 10);
        assert!(plan_same.before_submission.is_empty());
        assert!(plan_same.skipped.is_empty());
        assert_eq!(plan_same.deferred, vec![b.clone()]);

        // On the next frame with no overlap, disjoint member drains into before_submission.
        let plan_next = plan_pending_inits(vec![b.clone()], &list_uses, false, false, false, 11);
        assert_eq!(plan_next.before_submission, vec![b]);
        assert!(plan_next.deferred.is_empty());
        assert!(plan_next.skipped.is_empty());
    }

    #[test]
    fn plan_never_eagerly_discards_overlapping_unreferenced_member() {
        // Hazard 2a: an overlapping member (`has_overlap = true`) must NEVER be
        // eagerly discarded in `before_submission` by an unrelated submission —
        // not when `from_descriptor == true`, and not on a later frame — because
        // its overlapping peer A may still be live across submissions or frames.
        let unrelated = vec![usage(&[(0xC, disjoint_span(1, 0, 8192, 4096))])];
        let b_desc = TestPending {
            raw: 0xB,
            layout: crate::barriers::LAYOUT_COMMON,
            span: span(1, 0, 0, 2048),
            from_descriptor: true,
            created_frame: 10,
        };
        let plan_same = plan_pending_inits(vec![b_desc.clone()], &unrelated, false, false, false, 10);
        assert!(plan_same.before_submission.is_empty());
        assert!(plan_same.before_list.is_empty());
        assert!(plan_same.skipped.is_empty());
        assert_eq!(plan_same.deferred, vec![b_desc.clone()]);

        // Even on the next frame, still deferred (never clobbers cross-frame peer A).
        let plan_next = plan_pending_inits(vec![b_desc.clone()], &unrelated, false, false, false, 11);
        assert!(plan_next.before_submission.is_empty());
        assert!(plan_next.skipped.is_empty());
        assert_eq!(plan_next.deferred, vec![b_desc.clone()]);

        // Past POOL_RETIRE_FRAMES without ever being named, dropped to `skipped`
        // WITHOUT executing DISCARD so TO_INIT cannot leak COM references.
        let plan_aged = plan_pending_inits(
            vec![b_desc.clone()],
            &unrelated,
            false,
            false,
            false,
            10 + POOL_RETIRE_FRAMES + 1,
        );
        assert!(plan_aged.before_submission.is_empty());
        assert!(plan_aged.before_list.is_empty());
        assert!(plan_aged.deferred.is_empty());
        assert_eq!(plan_aged.skipped, vec![b_desc]);
    }

    #[test]
    fn plan_skips_same_list_overlap_instead_of_clobbering_live_reader() {
        // Hazard 2b(i): List 0 (or List 1) names BOTH live overlapping texture A
        // and newly placed texture B. A pre-list DISCARD of B would wipe A before
        // that list reads A; must be skipped so the title's in-list barrier handles it.
        let same_first = vec![usage(&[
            (0xA, span(1, 0, 0, 4096)),
            (0xB, span(1, 0, 0, 2048)),
        ])];
        let b = TestPending {
            raw: 0xB,
            layout: crate::barriers::LAYOUT_COMMON,
            span: span(1, 0, 0, 2048),
            from_descriptor: false,
            created_frame: 10,
        };
        let plan0 = plan_pending_inits(vec![b.clone()], &same_first, false, false, false, 10);
        assert!(plan0.before_submission.is_empty());
        assert!(plan0.before_list.is_empty());
        assert!(plan0.deferred.is_empty());
        assert_eq!(plan0.skipped, vec![b.clone()]);

        let same_later = vec![
            usage(&[(0xC, disjoint_span(1, 0, 8192, 4096))]),
            usage(&[(0xA, span(1, 0, 0, 4096)), (0xB, span(1, 0, 0, 2048))]),
        ];
        let plan1 = plan_pending_inits(vec![b.clone()], &same_later, false, false, false, 10);
        assert!(plan1.before_submission.is_empty());
        assert!(plan1.before_list.is_empty());
        assert!(plan1.deferred.is_empty());
        assert_eq!(plan1.skipped, vec![b]);
    }

    #[test]
    fn plan_never_falls_back_to_before_submission_for_typed_compute_earlier_overlap() {
        // Hazard 2b(ii): On a typed COMPUTE queue, List 0 reads live overlapping
        // texture A and List 1 uses B whose initial layout is graphics-only (not
        // compute-legal). Must skip synthetic discard rather than falling back to
        // `before_submission` (which would wipe A before List 0 reads it).
        let list_uses = vec![
            usage(&[(0xA, span(1, 0, 0, 4096))]),
            usage(&[(0xB, span(1, 0, 0, 2048))]),
        ];
        let b_rt = TestPending {
            raw: 0xB,
            layout: crate::barriers::LAYOUT_RENDER_TARGET,
            span: span(1, 0, 0, 2048),
            from_descriptor: false,
            created_frame: 10,
        };
        let plan = plan_pending_inits(vec![b_rt.clone()], &list_uses, true, true, false, 10);
        assert!(plan.before_submission.is_empty());
        assert!(plan.before_list.is_empty());
        assert!(plan.deferred.is_empty());
        assert_eq!(plan.skipped, vec![b_rt]);
    }

    #[test]
    fn plan_places_mid_submission_init_after_earlier_overlapping_list() {
        // List 0 reads overlapping texture A [0, 4096).
        // List 1 first uses newly placed texture B [0, 2048).
        // B must be discarded immediately before List 1 (NOT before List 0!).
        let list_uses = vec![
            usage(&[(0xA, span(1, 0, 0, 4096))]),
            usage(&[(0xB, span(1, 0, 0, 2048))]),
        ];
        let b = TestPending {
            raw: 0xB,
            layout: crate::barriers::LAYOUT_COMMON,
            span: span(1, 0, 0, 2048),
            from_descriptor: false,
            created_frame: 10,
        };
        let plan = plan_pending_inits(vec![b.clone()], &list_uses, false, false, false, 10);
        assert!(plan.before_submission.is_empty());
        assert_eq!(plan.before_list, vec![(1, vec![b])]);
        assert!(plan.deferred.is_empty());
        assert!(plan.skipped.is_empty());
    }

    #[test]
    fn plan_handles_compute_queue_with_and_without_earlier_overlap() {
        let list_uses = vec![
            usage(&[(0xA, span(1, 0, 0, 4096))]),
            usage(&[(0xB, span(1, 0, 0, 2048)), (0xC, disjoint_span(1, 0, 8192, 2048))]),
        ];
        let b_uav = TestPending {
            raw: 0xB,
            layout: crate::barriers::LAYOUT_UNORDERED_ACCESS,
            span: span(1, 0, 0, 2048),
            from_descriptor: false,
            created_frame: 10,
        };
        let c_uav = TestPending {
            raw: 0xC,
            layout: crate::barriers::LAYOUT_UNORDERED_ACCESS,
            span: disjoint_span(1, 0, 8192, 2048),
            from_descriptor: false,
            created_frame: 10,
        };
        // On a typed COMPUTE queue: C has no earlier overlap -> before_submission (on GRAPHICS + sync);
        // B overlaps List 0's A and has a compute-legal layout -> before_list[1] (on COMPUTE after List 0).
        let plan = plan_pending_inits(
            vec![b_uav.clone(), c_uav.clone()],
            &list_uses,
            true,
            true,
            false,
            10,
        );
        assert_eq!(plan.before_submission, vec![c_uav]);
        assert_eq!(plan.before_list, vec![(1, vec![b_uav])]);
        assert!(plan.deferred.is_empty());
        assert!(plan.skipped.is_empty());
    }

    #[test]
    fn plan_initialises_descriptor_created_texture_when_disjoint_and_defers_when_own_or_overlapping() {
        let b_disjoint = TestPending {
            raw: 0xB,
            layout: crate::barriers::LAYOUT_COMMON,
            span: disjoint_span(1, 0, 0, 2048),
            from_descriptor: true,
            created_frame: 10,
        };
        // Disjoint pool member (`has_overlap = false`) in title submission -> initialises ahead of submission for bindless shaders.
        let disjoint = vec![usage(&[(0xC, disjoint_span(1, 0, 8192, 4096))])];
        let plan_ok = plan_pending_inits(vec![b_disjoint.clone()], &disjoint, false, false, false, 10);
        assert_eq!(plan_ok.before_submission, vec![b_disjoint.clone()]);
        assert!(plan_ok.deferred.is_empty());
        assert!(plan_ok.skipped.is_empty());

        // Own (layer-internal) submission -> always deferred.
        let plan_own = plan_pending_inits(vec![b_disjoint.clone()], &disjoint, false, false, true, 10);
        assert!(plan_own.before_submission.is_empty());
        assert_eq!(plan_own.deferred, vec![b_disjoint]);

        // Overlapping pool member (`has_overlap = true`) -> deferred even when from_descriptor.
        let b_overlap = TestPending {
            raw: 0xB,
            layout: crate::barriers::LAYOUT_COMMON,
            span: span(1, 0, 0, 2048),
            from_descriptor: true,
            created_frame: 10,
        };
        let overlap = vec![usage(&[(0xA, span(1, 0, 0, 4096))])];
        let plan_ov = plan_pending_inits(vec![b_overlap.clone()], &overlap, false, false, false, 10);
        assert!(plan_ov.before_submission.is_empty());
        assert_eq!(plan_ov.deferred, vec![b_overlap]);
    }
}
