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
//! (`crate::regions`) is taken. A layout is made with it let go ([`place_in`]):
//! whoever asks for a place meanwhile waits for that making, with the
//! texture's lock held as when it waited for the lock, so a making takes no
//! texture's lock; `xiaohu_hle`'s table of pages is asked without waiting for
//! it. A place is fixed per member and nothing is reserved by asking: a copy
//! made and let go unused (another thread's was stored first) leaves nothing
//! behind.
//! A submission takes it for its look at the replaced layouts with only its
//! own lock held, and never while it looks at or makes slots.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES, D3D12_HEAP_FLAG_NONE,
    D3D12_HEAP_FLAGS, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
    D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_HEAP_TIER_2, ID3D12Heap, ID3D12Pageable,
    ID3D12Resource,
};
use windows::core::{GUID, HRESULT, IUnknown, Interface};

use Ordering::Relaxed;

const PAGE: usize = 64 << 10;
/// `D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT` (4 KiB).
const SMALL_ALIGN: u64 = 4 << 10;
/// Maximum default-aligned size probed for 4 KiB small-texture placement
/// (matches `d3d12ma/shim.cpp` `SMALL_MOST`).
const SMALL_MOST: u64 = 128 << 10;

/// A title object at an address of the pool.
#[derive(Clone)]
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
    /// The title's `InitialLayout` passed to `create_at_address`
    /// (`D3D12_BARRIER_LAYOUT`).
    initial_layout: u32,
}

/// Byte range of a resource placed in an alias-pool heap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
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

/// Metadata of a pooled texture currently in a defined (non-`UNDEFINED`) layout,
/// used by [`PoolOverlapTracker`] to detect cross-pass or cross-frame live overlap
/// between two textures sharing heap memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LivePoolEntry {
    pub(crate) raw: usize,
    pub(crate) address: usize,
    pub(crate) span: PoolSpan,
    pub(crate) layout: u32,
    pub(crate) first_live_frame: u64,
    pub(crate) last_seen_frame: u64,
    pub(crate) shape: [u32; 3],
    pub(crate) flags: u32,
    /// The title address of the texture that was last taken into use over
    /// this one's memory while this one was live, until this one is taken
    /// into use anew or its use after that is told ([`UsedAfterTaken`]).
    pub(crate) taken_over: Option<usize>,
}

/// Runtime cross-pass / cross-frame live-overlap detector for alias-pool textures.
///
/// Tracks overlapping placed textures (`span.has_overlap == true`) whose current
/// submitted layout is defined (at least one subresource `!= LAYOUT_UNDEFINED`).
/// If texture `A` remains in a defined layout while an overlapping peer `B`
/// (`A.span.overlaps(B.span)`) is also live after a command list submission,
/// emits a one-shot-per-pair conflict record naming both textures.
///
/// Such a pair alone is no fault: the title lets most textures go without a
/// barrier, and the later of the two takes memory whose bytes nothing reads
/// any more. It is one only if the title goes on using the earlier texture
/// with what it held ([`UsedAfterTaken`]), which is told apart.
#[derive(Default)]
struct PoolOverlapTracker {
    live: HashMap<usize, LivePoolEntry>,
    reported_pairs: HashSet<(usize, usize)>,
    /// The pairs told as [`UsedAfterTaken`].
    used_pairs: HashSet<(usize, usize)>,
}

/// A list used `texture` with what it held, not taking it out of the
/// undefined layout first, after the texture at title address `by` was
/// taken into use over its memory: what the list read there is the other's.
#[derive(Clone, Debug, PartialEq, Eq)]
struct UsedAfterTaken {
    texture: LivePoolEntry,
    by: usize,
}

/// Detected live-overlap conflict between two overlapping alias-pool textures.
#[derive(Clone, Debug, PartialEq, Eq)]
struct LiveOverlapConflict {
    existing: LivePoolEntry,
    incoming: LivePoolEntry,
}

impl PoolOverlapTracker {
    /// Applies one submitted command list's pooled-texture post-list states:
    /// releases (`live_layout == None`, i.e. all subresources in `LAYOUT_UNDEFINED`)
    /// are processed first so normal same-list handoffs (`A -> UNDEFINED`,
    /// `B: UNDEFINED -> live`) never false-positive; activations (`Some(layout)`)
    /// are then checked against every remaining live texture with an overlapping
    /// [`PoolSpan`]. Returns newly detected `(existing, incoming)` conflict pairs
    /// (deduplicated once per unordered `(addr_a, addr_b)` pair).
    #[cfg(test)]
    fn apply_list(
        &mut self,
        updates: &[(usize, usize, PoolSpan, Option<u32>, [u32; 3], u32)],
        frame: u64,
    ) -> Vec<LiveOverlapConflict> {
        self.apply(updates, &[], frame).0
    }

    /// As [`Self::apply_list`]. `anew`: for each of `updates`, whether the
    /// list first took the texture out of the undefined layout (true past
    /// its end), else it used what the texture held. Also the textures used
    /// so after another took their memory, once a pair.
    ///
    /// Only a texture that becomes live, or is taken anew, is looked at
    /// against the live ones: two that share memory were looked at together
    /// when the later of them became live. `updates` come in the order the
    /// list took them: of two over the same memory the later is told as the
    /// one that took it.
    fn apply(
        &mut self,
        updates: &[(usize, usize, PoolSpan, Option<u32>, [u32; 3], u32)],
        anew: &[bool],
        frame: u64,
    ) -> (Vec<LiveOverlapConflict>, Vec<UsedAfterTaken>) {
        let anew = |i: usize| anew.get(i).copied().unwrap_or(true);
        let mut used = Vec::new();
        for (i, &(raw, _, _, live_layout, _, _)) in updates.iter().enumerate() {
            // (One the list only lets go is not used.)
            if anew(i) || live_layout.is_none() {
                continue;
            }
            let Some(entry) = self.live.get_mut(&raw) else { continue };
            let Some(by) = entry.taken_over.take() else { continue };
            let pair = (entry.address, by);
            if self.used_pairs.len() < USED_PAIRS_MOST && self.used_pairs.insert(pair) {
                used.push(UsedAfterTaken { texture: entry.clone(), by });
            }
        }
        for &(raw, _, _, live_layout, _, _) in updates {
            if live_layout.is_none() {
                self.live.remove(&raw);
            }
        }
        let mut conflicts = Vec::new();
        for (i, &(raw, address, span, live_layout, shape, flags)) in updates.iter().enumerate() {
            let Some(layout) = live_layout else { continue };
            if !span.has_overlap {
                continue;
            }
            if !anew(i)
                && let Some(entry) = self.live.get_mut(&raw)
            {
                entry.layout = layout;
                entry.last_seen_frame = frame;
                continue;
            }
            let first_live_frame = self.live.get(&raw).map_or(frame, |e| e.first_live_frame);
            let incoming = LivePoolEntry {
                raw,
                address,
                span,
                layout,
                first_live_frame,
                last_seen_frame: frame,
                shape,
                flags,
                taken_over: None,
            };
            for existing in self.live.values_mut() {
                if existing.raw == raw || !existing.span.overlaps(span) {
                    continue;
                }
                existing.taken_over = Some(address);
                let key = if existing.address <= address {
                    (existing.address, address)
                } else {
                    (address, existing.address)
                };
                // Pairs are by title address, which the title hands out
                // again with every remade target (each upscaler or mode
                // change brings a new set): once [`REPORTED_PAIRS_MOST`] are
                // told, later ones are only counted, so neither the set nor
                // the log grows with the length of a session.
                if self.reported_pairs.contains(&key) {
                    continue;
                }
                if self.reported_pairs.len() >= REPORTED_PAIRS_MOST {
                    OVERLAPS_UNTOLD.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    continue;
                }
                self.reported_pairs.insert(key);
                conflicts.push(LiveOverlapConflict {
                    existing: existing.clone(),
                    incoming: incoming.clone(),
                });
            }
            self.live.insert(raw, incoming);
        }
        (conflicts, used)
    }

    fn remove(&mut self, raw: usize) {
        self.live.remove(&raw);
    }
}

static OVERLAP_TRACKER: OnceLock<Mutex<PoolOverlapTracker>> = OnceLock::new();

/// Live-overlap pairs told at most (`PoolOverlapTracker::reported_pairs`);
/// a normal start tells about 170.
const REPORTED_PAIRS_MOST: usize = 2048;
/// Pairs told as [`UsedAfterTaken`] at most.
const USED_PAIRS_MOST: usize = 64;
/// Live overlaps of pairs not told, seen after [`REPORTED_PAIRS_MOST`] were
/// told: sightings, not pairs (the set is not grown past the cap, so a pair
/// still live is counted again by each submission that touches it).
static OVERLAPS_UNTOLD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// For the long-run line (`crate::longrun`): live-overlap pairs told, and
/// sightings of untold pairs after the cap ([`OVERLAPS_UNTOLD`]). `None`: they
/// are not followed ([`watches_overlaps`]).
pub(crate) fn overlap_pairs() -> Option<(usize, u64)> {
    if !crate::perf_flags::pool_overlap_check() {
        return None;
    }
    let told = OVERLAP_TRACKER.get().map_or(0, |m| m.lock().unwrap_or_else(|e| e.into_inner()).reported_pairs.len());
    Some((told, OVERLAPS_UNTOLD.load(std::sync::atomic::Ordering::Relaxed)))
}

fn overlap_tracker() -> std::sync::MutexGuard<'static, PoolOverlapTracker> {
    OVERLAP_TRACKER
        .get_or_init(|| Mutex::new(PoolOverlapTracker::default()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Records the post-list live layouts of pooled textures touched by one
/// submitted command list and emits one line naming any overlapping
/// pair that is simultaneously live across lists or frames, and one naming a
/// texture used with what it held after another took its memory
/// ([`PoolOverlapTracker::apply`], whose `anew` this is).
pub(crate) fn note_submitted_pool_textures(
    updates: &[(usize, usize, PoolSpan, Option<u32>, [u32; 3], u32)],
    anew: &[bool],
    frame: u64,
) {
    if updates.is_empty() {
        return;
    }
    let (conflicts, used) = overlap_tracker().apply(updates, anew, frame);
    for u in used {
        let t = &u.texture;
        tracing::info!(
            pool_id = t.span.pool_id,
            frame,
            address = format_args!("{:#x}", t.address),
            size_kb = t.span.size >> 10,
            layout = t.layout,
            flags = format_args!("{:#x}", t.flags),
            mips = t.shape[0],
            live_since_frame = t.first_live_frame,
            taken_by = format_args!("{:#x}", u.by),
            "alias pool: a texture is used with what it held after another was taken into use over its memory: what it \
             shows there is the other's (told once a pair, {USED_PAIRS_MOST} at most)"
        );
    }
    for c in conflicts {
        let a = &c.existing;
        let b = &c.incoming;
        let cross_frame = a.first_live_frame < frame;
        tracing::info!(
            pool_id = a.span.pool_id,
            heap = a.span.heap,
            frame,
            cross_frame,
            existing_addr = format_args!("{:#x}", a.address),
            existing_offset = format_args!("{:#x}", a.span.offset),
            existing_size_kb = a.span.size >> 10,
            existing_layout = a.layout,
            existing_flags = format_args!("{:#x}", a.flags),
            existing_mips = a.shape[0],
            existing_live_since_frame = a.first_live_frame,
            incoming_addr = format_args!("{:#x}", b.address),
            incoming_offset = format_args!("{:#x}", b.span.offset),
            incoming_size_kb = b.span.size >> 10,
            incoming_layout = b.layout,
            incoming_flags = format_args!("{:#x}", b.flags),
            incoming_mips = b.shape[0],
            "alias pool: live overlap detected between two textures sharing heap memory (one was not transitioned to UNDEFINED before the other became live; said once per pair)"
        );
    }
}

/// Whether the lists submitted are to tell their pooled textures
/// ([`note_submitted_pool_textures`]): a layout of the pool is alive, so that a
/// texture may lie in one, and somebody asked (`XIAOHU_POOL_OVERLAP_CHECK`).
/// Nothing but log lines comes of it.
#[inline]
pub(crate) fn watches_overlaps() -> bool {
    POOLS_ALIVE.load(Relaxed) != 0 && crate::perf_flags::pool_overlap_check()
}

/// Removes a dropped pooled host texture from [`OVERLAP_TRACKER`].
pub(crate) fn note_texture_dropped(raw: usize) {
    if let Some(m) = OVERLAP_TRACKER.get() {
        m.lock().unwrap_or_else(|e| e.into_inner()).remove(raw);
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
    /// Title addresses of persistent pool members intentionally excluded from
    /// alias-pool heap placement so they receive lazy committed memory of their
    /// own on first use without bumping `COUNT[LATE]`.
    excluded: HashSet<usize>,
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
    retire_stale_in(&STATE, pool_now);
}

/// [`retire_stale_layouts`] of `state`. `now` ([`pool_now`]) is asked with the
/// lock held: asked before the wait for it, a layout made and a refusal noted
/// meanwhile, of a newer placement, would be replaced and forgotten.
fn retire_stale_in(state: &Mutex<Option<State>>, now: impl FnOnce() -> (u64, Vec<(usize, usize)>)) {
    let mut let_go = LetGo::default();
    let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
    let (placement, live) = now();
    if let Some(s) = g.as_mut() {
        (let_go.ids, let_go.heaps) = s.catch_up(placement, &live);
    } else {
        LAST_CHECKED_PLACEMENT.store(placement, Relaxed);
    }
}

/// Which placement of the pool there is now, and its reservations: at least
/// those of that placement (`crate::regions::pool_placements`).
fn pool_now() -> (u64, Vec<(usize, usize)>) {
    let placement = crate::regions::pool_placements();
    (placement, crate::regions::pool_ranges())
}

/// What a replacement of layouts leaves to do ([`State::replace`]), done when
/// dropped, on the way out of a panic too: the ids of their pools go to the
/// cleanup of slots, the heaps no title object outlived to retirement. To be
/// declared before [`STATE`]'s guard and a [`Making`], so that it comes behind
/// both: what ends there may take that lock, or the lock of a texture whose
/// thread waits for the making.
#[derive(Default)]
struct LetGo {
    ids: Vec<u64>,
    heaps: Vec<Heaps>,
}

impl Drop for LetGo {
    fn drop(&mut self) {
        for id in std::mem::take(&mut self.ids) {
            enqueue_retire(id);
        }
        retire(std::mem::take(&mut self.heaps));
    }
}

/// Called from `Host::texture_send` on the submitter thread before the new
/// submission's command lists execute: advances retiring alias pools through
/// `WaitFrames -> WaitFence`, then has the `HostHeap::kept` slots pointing into
/// fence-completed retired pools looked at.
///
/// The fence tells only of submissions up to the one that armed it. A title
/// object of the layout may outlive it, its slot be read by every submission
/// since, and those run now: so nothing is written here. The look is the next
/// submission's (`crate::host` `let_replaced_pools_go`): under the submission
/// lock, after every flight has landed, and only of slots that no longer show
/// what their record names.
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
    if crate::perf_flags::pool_retire_by_look() {
        let looks = {
            let mut g = state();
            g.as_mut().map_or(0, |s| {
                let looks = s.look_again(&ready);
                s.publish();
                looks
            })
        };
        let (pools_alive, heaps_alive, bytes_alive) = alive();
        tracing::info!(
            "alias pool: retired pool(s) {ready:?} have settled: {looks} of them looked at once more at the next \
             submission; {pools_alive} pool(s) alive ({heaps_alive} heap(s), {} MB)",
            bytes_alive >> 20,
        );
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

/// Share the layout's one COM reference with retirement so that [`left`]
/// does not count the retirement itself as a placed resource.
type Heaps = Arc<[ID3D12Heap]>;

/// A layout the title replaced: it placed the pool again, or freed the
/// reservation. Nothing is placed in its heaps any more.
struct Replaced {
    placement: u64,
    /// The layout's id ([`Layout::id`]).
    id: u64,
    /// Held here so that a resource placed in one is known by it
    /// ([`heap_of`]): no other heap has its address meanwhile.
    heaps: Heaps,
    /// The view slots that let go of a resource in them, the looks made
    /// for such slots, and when the next is due (`crate::host::now_ms`;
    /// `u64::MAX`: none).
    slots: usize,
    looks: u64,
    due: u64,
    eviction: Eviction,
}

/// When a replaced layout's heaps are handed to retirement for eviction
/// ([`Evicted`]). A view slot goes on showing a resource of the layout
/// until a look makes the slot again (`crate::host`
/// `let_replaced_pools_go`), and a look keeps the slot of a title object
/// that lives: so the heaps of a layout a title object outlived go only
/// after a look begun after the release of the last of them.
enum Eviction {
    /// Handed to retirement.
    Handed,
    /// These title objects of the layout live ([`State::objects`]' keys).
    Owners(HashSet<usize>),
    /// The last of them was released: the next look begun hands the heaps
    /// to retirement when it ends.
    Released,
    /// A look began after the last release: it hands the heaps to
    /// retirement when it ends.
    Looking,
}

/// A replaced layout's end here ([`State::ended`], [`State::looked`]).
struct Ended {
    layout: Replaced,
    /// How many resources are still placed in its heaps.
    left: usize,
}

/// What a look at the slots of replaced layouts ends with
/// ([`State::looked`]).
struct Looked {
    /// The layouts let go of.
    ended: Vec<Ended>,
    /// The heaps to hand to retirement for eviction.
    evict: Vec<Heaps>,
}

/// The looks made for the slots of a replaced layout, the second this long
/// after the first and each later one that much longer after the one before:
/// the last is 45 seconds after the first. While a title object of the
/// layout lives, none is made after the last; its release brings one more.
const LOOKS: u64 = 10;
const LOOK_AGAIN_MS: u64 = 1000;
/// The looks after which a list never submitted is looked for that still
/// holds a replaced layout ([`lists_due`]): by then what submissions held is
/// long back.
const LISTS_AFTER: u64 = 3;
/// A look left such a layout behind ([`lists_due`]).
static LISTS_DUE: AtomicBool = AtomicBool::new(false);
#[derive(Default)]
struct State {
    /// By address.
    members: BTreeMap<usize, Member>,
    /// Unlike `members`, retain every object at an address until its own
    /// release, with the placement in which it was registered.
    objects: HashMap<usize, (usize, u64)>,
    layouts: Vec<Layout>,
    replaced: Vec<Replaced>,
    /// Reservations (with their placement) no heap could be made for: not
    /// tried again.
    refused: Vec<(usize, usize, u64)>,
    /// A layout is being made with the lock let go ([`place_in`]).
    making: bool,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for State {}

impl State {
    /// The layouts of placements before `placement`, and of reservations
    /// not in `live`, are replaced. Returns their pool ids for retired-pool
    /// cleanup alongside heaps of layouts no title object outlived, ready for
    /// immediate retirement: the look due at once makes their slots again
    /// before the next submission is sent.
    fn replace(&mut self, placement: u64, live: &[(usize, usize)]) -> (Vec<u64>, Vec<Heaps>) {
        let mut dropped_ids = Vec::new();
        let mut due = Vec::new();
        for l in self.layouts.extract_if(.., |l| l.placement < placement || !live.contains(&l.range)) {
            dropped_ids.push(l.id);
            let owners: HashSet<_> = self
                .objects
                .iter()
                .filter_map(|(&object, &(address, since))| {
                    (since <= l.placement && l.places.contains_key(&address)).then_some(object)
                })
                .collect();
            let heaps: Heaps = l.heaps.into();
            let eviction = if owners.is_empty() {
                due.push(heaps.clone());
                Eviction::Handed
            } else {
                Eviction::Owners(owners)
            };
            self.replaced.push(Replaced {
                placement: l.placement,
                id: l.id,
                heaps,
                slots: 0,
                looks: 0,
                due: 0,
                eviction,
            });
        }
        (dropped_ids, due)
    }

    /// The title's pool is at `placement` now, its reservations are `live`:
    /// [`State::replace`], and what was refused for others is forgotten.
    fn catch_up(&mut self, placement: u64, live: &[(usize, usize)]) -> (Vec<u64>, Vec<Heaps>) {
        let left = self.replace(placement, live);
        self.publish();
        self.refused.retain(|r| r.2 == placement && live.contains(&(r.0, r.1)));
        LAST_CHECKED_PLACEMENT.store(placement, Relaxed);
        left
    }

    /// `object` at `address` ended. A layout it was the last live title
    /// object of is due a look at once; its heaps go after that look
    /// ([`Eviction::Released`]), not here. Whether a look became due.
    fn gone(&mut self, object: usize, address: usize) -> bool {
        if self.members.get(&address).is_some_and(|m| m.object == object) {
            self.members.remove(&address);
        }
        if self.objects.remove(&object).is_none() {
            return false;
        }
        let mut due = false;
        for r in &mut self.replaced {
            if let Eviction::Owners(owners) = &mut r.eviction
                && owners.remove(&object)
                && owners.is_empty()
            {
                r.eviction = Eviction::Released;
                r.due = 0;
                due = true;
            }
        }
        due
    }

    /// Takes the replaced layouts with nothing placed in their heaps
    /// (`left`: how many resources are). A member need not have made a host
    /// copy: one that lives does not keep empty heaps.
    fn ended(&mut self, left: impl Fn(&Replaced) -> usize) -> Vec<Ended> {
        self.replaced
            .extract_if(.., |r| left(r) == 0)
            .map(|layout| Ended { layout, left: 0 })
            .collect()
    }

    /// A look at the slots of the replaced layouts due at time `now` begins:
    /// their heaps, by address. It follows every release already made
    /// ([`Eviction::Looking`]).
    fn due(&mut self, now: u64) -> Vec<usize> {
        let mut heaps = Vec::new();
        for r in self.replaced.iter_mut().filter(|r| r.due <= now) {
            if matches!(r.eviction, Eviction::Released) {
                r.eviction = Eviction::Looking;
            }
            heaps.extend(r.heaps.iter().map(raw));
        }
        heaps
    }

    /// The slots of replaced layouts were looked for at time `now`, and
    /// `slots` of them let go of resources in a layout's heaps (`None`: that
    /// layout was not looked for). Hands the heaps of the layouts whose look
    /// began after their last title object's release to retirement; takes
    /// the layouts with nothing placed in their heaps now, and those looked
    /// for [`LOOKS`] times that no title object of theirs keeps.
    fn looked(
        &mut self,
        now: u64,
        slots: impl Fn(&Replaced) -> Option<usize>,
        left: impl Fn(&Replaced) -> usize,
    ) -> Looked {
        let mut evict = Vec::new();
        for r in &mut self.replaced {
            let Some(slots) = slots(r) else { continue };
            r.slots += slots;
            r.looks += 1;
            r.due = now + LOOK_AGAIN_MS * r.looks;
            match r.eviction {
                Eviction::Looking => {
                    evict.push(r.heaps.clone());
                    r.eviction = Eviction::Handed;
                }
                // Released while this look went on, which began before it
                // and kept its slots: the next is due at once.
                Eviction::Released => r.due = 0,
                // Looked at again only once the last of them is released.
                Eviction::Owners(_) if r.looks >= LOOKS => r.due = u64::MAX,
                Eviction::Owners(_) | Eviction::Handed => {}
            }
        }
        let mut ended = self.ended(&left);
        ended.extend(
            self.replaced
                .extract_if(.., |r| r.looks >= LOOKS && matches!(r.eviction, Eviction::Handed))
                .map(|layout| Ended { left: left(&layout), layout }),
        );
        Looked { ended, evict }
    }

    /// The replaced layouts `ids` are due a look at the next submission, one
    /// beside those of [`LOOKS`] (the count and the later ones' times stay).
    /// How many of them are still here.
    fn look_again(&mut self, ids: &[u64]) -> usize {
        let mut found = 0;
        for r in self.replaced.iter_mut().filter(|r| ids.contains(&r.id)) {
            r.due = 0;
            r.looks = r.looks.saturating_sub(1);
            found += 1;
        }
        found
    }

    /// The layouts (by id) that something still holds [`LISTS_AFTER`] looks
    /// or more after the title replaced them, with every title object of
    /// theirs released.
    fn left_behind(&self) -> Vec<u64> {
        let left = |r: &&Replaced| r.looks >= LISTS_AFTER && matches!(r.eviction, Eviction::Handed);
        self.replaced.iter().filter(left).map(|r| r.id).collect()
    }

    /// The making of the layout of a reservation's placement ended with
    /// `laid`: it stands from here on, or is noted so that it is not tried
    /// again. The answer to the ask it was made for.
    fn laid(
        &mut self,
        (range, placement): ((usize, usize), u64),
        (address, desc): (usize, &D3D12_RESOURCE_DESC),
        laid: Result<Layout, Why>,
    ) -> Answer {
        match laid {
            Ok(layout) => {
                let textures = if crate::perf_flags::tex_obj_ahead().is_enabled() {
                    collect_placed_texture_objects(&layout, &self.members, range, address)
                } else {
                    Vec::new()
                };
                let place = lookup_place(&layout, address, desc);
                self.layouts.push(layout);
                self.publish();
                Answer { place, laid_out: true, textures }
            }
            Err(Why::Busy) => {
                COUNT[BUSY].fetch_add(1, Relaxed);
                Answer::default()
            }
            Err(why @ (Why::NoHeap | Why::Room)) => {
                COUNT[NO_HEAP].fetch_add(u64::from(matches!(why, Why::NoHeap)), Relaxed);
                self.refused.push((range.0, range.1, placement));
                Answer::default()
            }
        }
    }

    /// Tells [`replaced_due`] what there is to look at.
    fn publish(&self) {
        OLDEST.store(self.layouts.iter().map(|l| l.placement).min().unwrap_or(u64::MAX), Relaxed);
        DUE.store(self.replaced.iter().map(|r| r.due).min().unwrap_or(u64::MAX), Relaxed);
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// Told when the making of a layout is over ([`State::making`]).
static LAID_OUT_NOW: Condvar = Condvar::new();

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
const EVICTED: usize = 10;
const NOT_EVICTED: usize = 11;
const COUNTS: usize = 12;
static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
/// Of the layout made last: members, the bytes of a host copy each, the
/// heaps' bytes.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The title made `object`, of host description `desc`, at `[address,
/// end)` (a buffer's: its bytes on 64 KiB): a member, if the address is in
/// the pool.
/// `casts`: the formats a texture's host copy is made castable to.
/// `initial_layout`: the `D3D12_BARRIER_LAYOUT` passed to `create_at_address`.
pub(crate) fn member(
    object: usize,
    address: usize,
    end: usize,
    desc: D3D12_RESOURCE_DESC,
    casts: Box<[u32]>,
    initial_layout: u32,
) {
    if crate::regions::pool_range_of(address).is_none() {
        return;
    }
    let mut g = state();
    let s = g.get_or_insert_with(State::default);
    s.objects.insert(object, (address, crate::regions::pool_placements()));
    s.members.insert(address, Member { object, end, desc, casts, initial_layout });
}

#[cfg(test)]
thread_local! {
    /// Run with [`gone`]'s arguments as it is entered, before anything can
    /// return early: tests of when a release reaches the pool.
    pub(crate) static ON_GONE: std::cell::RefCell<Option<Box<dyn FnMut(usize, usize)>>> =
        const { std::cell::RefCell::new(None) };
}

/// `object` at `address` ended. The heaps of a layout it outlived go after
/// the next look at the slots ([`replaced_due`]), not here: a slot may
/// still show it.
pub(crate) fn gone(object: usize, address: usize) {
    #[cfg(test)]
    ON_GONE.with_borrow_mut(|probe| {
        if let Some(probe) = probe {
            probe(object, address);
        }
    });
    let mut g = state();
    let Some(s) = g.as_mut() else { return };
    if s.gone(object, address) {
        s.publish();
    }
}

/// Where the host copy of the texture at `address`, of host description
/// `desc`, is placed: the heap and its byte span (including pool id, heap
/// index, offset, and size). `None`: it is made with memory of its own.
pub(crate) fn texture(address: usize, desc: &D3D12_RESOURCE_DESC) -> Option<(ID3D12Heap, PoolSpan, u64)> {
    let found = place(address, desc);
    if found.is_some() {
        COUNT[PLACED_TEXTURES].fetch_add(1, Relaxed);
    }
    found
}

/// Alias-pool placement status of a texture address for off-frame pre-creation
/// (`XIAOHU_TEX_OBJ_AHEAD`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PoolStatus {
    /// Address lies outside any alias-pool reservation.
    OutsidePool,
    /// Address has an exact placed slot in an active alias-pool layout matching `desc`
    /// (`0` MiB extra VRAM).
    Placed,
    /// Address lies inside an alias-pool reservation, but is excluded (persistent
    /// compositing texture), not yet laid out, or not placed in the active layout.
    PoolIneligible,
}

fn classify_layout_member(
    layout: &Layout,
    address: usize,
    desc: &D3D12_RESOURCE_DESC,
) -> PoolStatus {
    if layout.excluded.contains(&address) {
        return PoolStatus::PoolIneligible;
    }
    match layout.places.get(&address) {
        Some(place) if same(&place.desc, desc) => PoolStatus::Placed,
        _ => PoolStatus::PoolIneligible,
    }
}

/// Read-only alias-pool placement check for `(address, desc)`: never lays out
/// a pool and never mutates `COUNT` telemetry.
pub(crate) fn texture_status(address: usize, desc: &D3D12_RESOURCE_DESC) -> PoolStatus {
    if address == 0 {
        return PoolStatus::OutsidePool;
    }
    let Some(range) = crate::regions::pool_range_of(address) else {
        return PoolStatus::OutsidePool;
    };
    let placement = crate::regions::pool_placements();
    let g = state();
    let Some(s) = g.as_ref() else {
        return PoolStatus::PoolIneligible;
    };
    let Some(layout) = s
        .layouts
        .iter()
        .find(|l| l.range == range && l.placement == placement)
    else {
        return PoolStatus::PoolIneligible;
    };
    classify_layout_member(layout, address, desc)
}

/// Collects the resource object addresses of every texture actually placed in
/// `layout.places` (excluding buffers, `trigger_address`, `layout.excluded`
/// persistent/compositing textures, and unbacked members) in deterministic
/// address order.
fn collect_placed_texture_objects(
    layout: &Layout,
    members: &BTreeMap<usize, Member>,
    range: (usize, usize),
    trigger_address: usize,
) -> Vec<usize> {
    let mut objects = Vec::new();
    for (&member_addr, member) in members.range(range.0..range.1) {
        if member_addr == trigger_address
            || member.object == 0
            || member.desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER
            || layout.excluded.contains(&member_addr)
        {
            continue;
        }
        if let Some(place) = layout.places.get(&member_addr)
            && place.desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER
        {
            objects.push(member.object);
        }
    }
    objects
}

/// As [`texture`], for the host copy of the buffer at `address` of `size`
/// bytes (on 64 KiB).
pub(crate) fn buffer(address: usize, size: u64) -> Option<(ID3D12Heap, u64, u64)> {
    let found = place(address, &buffer_desc(size)).map(|(heap, span, _)| (heap, span.offset, span.pool_id));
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
const HEAP_PTR_SIZE: u32 = size_of::<*mut std::ffi::c_void>() as u32;

/// Whether host resource `resource` was placed in a pool's heap ([`hold`]):
/// its memory is other members' too, so what it held before the title took
/// it into use again is not what it was left with.
pub(crate) fn pooled(resource: &ID3D12Resource) -> bool {
    pooled_with(
        |size, data| {
            // SAFETY: a plain query on a live object; `data` is either `None`
            // for a size-only probe or points to a `HEAP_PTR_SIZE`-byte slot
            // matching `*size`.
            unsafe { resource.GetPrivateData(&KEY, size, data) }
        },
        |raw| {
            // SAFETY: `heap_of_with` only invokes `release` when `GetPrivateData`
            // succeeded with `size == HEAP_PTR_SIZE` and a non-null interface
            // pointer from `hold`, so the host added a reference that ends here.
            drop(unsafe { <ID3D12Heap as windows::core::Interface>::from_raw(raw) });
        },
    )
}

/// The address of the heap `resource` was made to hold ([`hold`]), if any:
/// to compare with heaps held meanwhile ([`replaced_due`]).
pub(crate) fn heap_of(resource: &ID3D12Resource) -> Option<usize> {
    heap_of_with(
        |size, data| {
            // SAFETY: a plain query on a live object, into a place of the size
            // given for the one pointer `hold` keeps there.
            unsafe { resource.GetPrivateData(&KEY, size, data) }
        },
        |raw| {
            // SAFETY: `heap_of_with` only invokes `release` when `GetPrivateData`
            // succeeded with `size == HEAP_PTR_SIZE` and a non-null interface
            // pointer from `hold`, so the host added a reference that ends here.
            drop(unsafe { <ID3D12Heap as windows::core::Interface>::from_raw(raw) });
        },
    )
}

fn pooled_with(
    mut query: impl FnMut(&mut u32, Option<*mut std::ffi::c_void>) -> windows::core::Result<()>,
    release: impl FnOnce(*mut std::ffi::c_void),
) -> bool {
    let mut size = 0u32;
    let asked = query(&mut size, None);
    match size_probe(&asked, size) {
        SizeProbe::Found => true,
        SizeProbe::Missing => false,
        SizeProbe::RetryBuffered => heap_of_with(query, release).is_some(),
    }
}

fn heap_of_with(
    mut query: impl FnMut(&mut u32, Option<*mut std::ffi::c_void>) -> windows::core::Result<()>,
    release: impl FnOnce(*mut std::ffi::c_void),
) -> Option<usize> {
    let mut raw: *mut std::ffi::c_void = std::ptr::null_mut();
    let mut size = HEAP_PTR_SIZE;
    query(&mut size, Some((&raw mut raw).cast())).ok()?;
    if size != HEAP_PTR_SIZE || raw.is_null() {
        return None;
    }
    release(raw);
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
    let (dropped_ids, due, ended, heaps) = {
        let mut g = state();
        let s = g.as_mut()?;
        let (dropped_ids, due) = s.replace(placement, &crate::regions::pool_ranges());
        let ended = s.ended(left);
        let heaps = s.due(now);
        s.publish();
        (dropped_ids, due, ended, heaps)
    };
    for id in dropped_ids {
        enqueue_retire(id);
    }
    retire(due);
    ended.into_iter().for_each(Ended::say);
    (!heaps.is_empty()).then_some(heaps)
}

/// The slots that showed resources in `heaps` ([`replaced_due`]'s at `now`)
/// were looked for, and as many as `slots` has for each let go of them. A
/// layout a title object outlived has its heaps handed to retirement here,
/// by the first look begun after the release of the last of them, so after
/// the submission this look is made for. A layout's heaps are let go here
/// with the last resource in them, or after [`LOOKS`] looks: what is placed
/// in them then holds them, as before.
pub(crate) fn replaced_looked(now: u64, heaps: &[usize], slots: &[usize]) {
    let of = |r: &Replaced| {
        let theirs = |heap: usize| r.heaps.iter().any(|own| raw(own) == heap);
        heaps.iter().zip(slots).filter(|&(&heap, _)| theirs(heap)).map(|(_, &n)| n).reduce(|a, b| a + b)
    };
    let Looked { ended, evict } = {
        let mut g = state();
        let Some(s) = g.as_mut() else { return };
        let looked = s.looked(now, of, left);
        s.publish();
        if crate::perf_flags::alias_lists_let_go() && !s.left_behind().is_empty() {
            LISTS_DUE.store(true, Relaxed);
        }
        looked
    };
    retire(evict);
    ended.into_iter().for_each(Ended::say);
}

/// The layouts (by id) the title replaced and released whose memory is still
/// held, once after each look that found any: for the title's lists that were
/// recorded and never submitted (`crate::list::let_go_of_replaced_pools`).
/// `None`, at the cost of a load, otherwise.
pub(crate) fn lists_due() -> Option<Vec<u64>> {
    if !LISTS_DUE.load(Relaxed) || !LISTS_DUE.swap(false, Relaxed) {
        return None;
    }
    let pools = state().as_ref().map(State::left_behind)?;
    (!pools.is_empty()).then_some(pools)
}

fn raw(heap: &ID3D12Heap) -> usize {
    windows::core::Interface::as_raw(heap) as usize
}

fn retire(due: Vec<Heaps>) {
    for heaps in due {
        #[cfg(test)]
        HANDED.fetch_add(1, Relaxed);
        crate::host::retire_after_lists(Evicted(heaps), crate::host::retire);
    }
}

/// Replaced alias-pool layouts evicted by the driver since the start
/// (`crate::hitch_light`).
pub(crate) fn evicted_so_far() -> u64 {
    COUNT[EVICTED].load(Relaxed)
}

/// Layouts' heaps handed to retirement for eviction, counted as they are
/// handed (the driver call comes later, on the worker).
#[cfg(test)]
static HANDED: AtomicU64 = AtomicU64::new(0);

/// Since the start: the layouts whose heaps were handed to retirement for
/// eviction, and those the driver evicted.
#[cfg(test)]
pub(crate) fn evictions() -> (u64, u64) {
    (HANDED.load(Relaxed), COUNT[EVICTED].load(Relaxed))
}

/// Dropped after the last submission that could use these heaps. An idle
/// retire can drop inline under a texture lock, and synchronous completion
/// under the submission lock. Only the worker makes the driver call.
struct Evicted(Heaps);

impl Drop for Evicted {
    fn drop(&mut self) {
        if self.0.is_empty() {
            return;
        }
        static WORKER: OnceLock<Option<Arc<crate::work_queue::WorkQueue<Heaps>>>> = OnceLock::new();
        let worker = WORKER.get_or_init(|| {
            crate::work_queue::spawn_pool("xiaohu-pool-evict", 1, None, 0, |_| {}, |heaps: Heaps| {
                let Some(host) = crate::host::host_if_initialized() else { return };
                if evict(&heaps, |heaps| {
                    let pageables: Vec<_> = heaps.iter().cloned().map(|h| Some(ID3D12Pageable::from(h))).collect();
                    // SAFETY: the host created these heaps, held through the call.
                    // The layout is retired, its title objects are gone and
                    // host::retire has waited out all outstanding submissions.
                    unsafe { host.device.Evict(&pageables) }
                }) {
                    COUNT[EVICTED].fetch_add(1, Relaxed);
                }
            })
        });
        if !worker.as_ref().is_some_and(|q| q.push(self.0.clone())) {
            COUNT[NOT_EVICTED].fetch_add(1, Relaxed);
        }
    }
}

fn evict<T>(heaps: &[T], driver: impl FnOnce(&[T]) -> windows::core::Result<()>) -> bool {
    if heaps.is_empty() {
        return false;
    }
    if let Err(e) = driver(heaps) {
        COUNT[NOT_EVICTED].fetch_add(1, Relaxed);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                error = %e,
                "alias pool: Evict failed, leaving the heaps to their last resource (said once)"
            );
        });
        return false;
    }
    true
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
        let Replaced { placement, id, heaps, slots, looks, .. } = self.layout;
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
        if self.left != 0 {
            let alive: Vec<_> = {
                let placed = PLACED.lock().unwrap_or_else(|e| e.into_inner());
                placed.iter().filter(|(of, _)| *of == id).filter_map(|(_, texture)| texture.upgrade()).collect()
            };
            // Of each, the holds of its host copy (one is this look's own),
            // and the references to its resource beside the copy's.
            let holds: Vec<(usize, u32)> = alive
                .iter()
                .map(|texture| {
                    let others = crate::host::references(&texture.texture).saturating_sub(1);
                    (Arc::strong_count(texture).saturating_sub(1), others)
                })
                .collect();
            let first: Vec<String> = alive
                .iter()
                .zip(&holds)
                .take(4)
                .map(|(texture, (holds, others))| {
                    format!(
                        "{:#x} (format {}, layout {:?}, {holds} + {others})",
                        texture.pool_addr(),
                        texture.format(),
                        texture.live_layout()
                    )
                })
                .collect();
            let staged = crate::descriptor::stage::waiting();
            tracing::info!("{}", held_text(placement, self.left, &holds, staged, &first.join(", ")));
        }
    }
}

/// The textures placed in the heaps of the pool's layouts, by the layout's
/// id: for what holds a layout the title replaced long ago ([`Ended::say`]).
static PLACED: Mutex<Vec<(u64, std::sync::Weak<crate::resource::HostTexture>)>> = Mutex::new(Vec::new());

/// `texture` was made; noted if it lies in a heap of the pool's.
pub(crate) fn note_placed(texture: &Arc<crate::resource::HostTexture>) {
    let Some(span) = texture.pool_span() else { return };
    let mut placed = PLACED.lock().unwrap_or_else(|e| e.into_inner());
    // Those gone leave where the list would grow.
    if placed.len() == placed.capacity() {
        placed.retain(|(_, texture)| texture.strong_count() != 0);
    }
    placed.push((span.pool_id, Arc::downgrade(texture)));
}

/// What still holds the layout of placement `placement`, of whose `left`
/// resources the textures named in `first` (the first few) have as many
/// holds of their host copy, and as many other references to their resource,
/// as `holds` has. A list that names a texture holds the copy (twice where a
/// barrier names it) and takes no reference to the resource; a staged view,
/// a view slot and a depth twin take one. The rest are buffers, or are held
/// by references alone. `staged`: `crate::descriptor::stage::waiting`.
fn held_text(placement: u64, left: usize, holds: &[(usize, u32)], staged: (usize, u64), first: &str) -> String {
    format!(
        "alias pool: what holds placement {placement}: {} of the {left} resources are textures whose host copy is held \
         ({} holds; {} of them by lists alone, no view or twin refers to them), {} are buffers or held by views alone; \
         {} ended staged views and sets wait, the oldest live list was made live {} lists ago{}{first}",
        holds.len(),
        holds.iter().map(|h| h.0).sum::<usize>(),
        holds.iter().filter(|h| h.1 == 0).count(),
        left.saturating_sub(holds.len()),
        staged.0,
        staged.1,
        if first.is_empty() { "" } else { "; the first, by title address (holds + other references): " },
    )
}

/// Outcome of a null-buffer `GetPrivateData` size query in [`pooled`]:
/// runtimes may answer with `S_OK` or `DXGI_ERROR_MORE_DATA` and the pointer
/// size; runtimes that reject a null `pData` with `E_INVALIDARG` or return
/// `DXGI_ERROR_MORE_DATA` without writing a size are retried with a buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SizeProbe {
    /// Entry exists with a pointer-sized payload (`S_OK` or `DXGI_ERROR_MORE_DATA`).
    Found,
    /// No pooled heap entry (`DXGI_ERROR_NOT_FOUND`, zero/mismatched size, or other error).
    Missing,
    /// The runtime rejected the null-buffer probe (`E_INVALIDARG`) or reported
    /// `DXGI_ERROR_MORE_DATA` without writing the required size; confirm with a
    /// pointer-sized buffer via [`heap_of_with`].
    RetryBuffered,
}

fn size_probe(asked: &windows::core::Result<()>, size: u32) -> SizeProbe {
    use windows::Win32::Foundation::E_INVALIDARG;
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_MORE_DATA;
    match asked {
        Ok(()) if size == HEAP_PTR_SIZE => SizeProbe::Found,
        Ok(()) => SizeProbe::Missing,
        Err(e) if e.code() == DXGI_ERROR_MORE_DATA => {
            if size == HEAP_PTR_SIZE {
                SizeProbe::Found
            } else if size == 0 {
                SizeProbe::RetryBuffered
            } else {
                SizeProbe::Missing
            }
        }
        Err(e) if e.code() == E_INVALIDARG => SizeProbe::RetryBuffered,
        Err(_) => SizeProbe::Missing,
    }
}

#[cfg(test)]
mod held_tests {
    use super::{HEAP_PTR_SIZE, heap_of_with, pooled_with};
    use std::ffi::c_void;
    use windows::Win32::Foundation::E_INVALIDARG;
    use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_MORE_DATA, DXGI_ERROR_NOT_FOUND};

    fn held(asked: &windows::core::Result<()>, size: u32) -> bool {
        matches!(super::size_probe(asked, size), super::SizeProbe::Found)
    }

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
        assert!(!held(&Err(E_INVALIDARG.into()), 0));
        assert!(!held(&Ok(()), 4));
        assert!(!held(&Err(DXGI_ERROR_MORE_DATA.into()), 16));
    }

    #[test]
    fn pooled_falls_back_to_buffered_query_on_e_invalidarg() {
        let fake_ptr = std::ptr::without_provenance_mut::<c_void>(0x1234_5678);

        // Pooled case: null-buffer probe rejected with E_INVALIDARG, buffered retry succeeds.
        let mut calls = 0usize;
        let mut released = Vec::new();
        let is_pooled = pooled_with(
            |size, data| {
                calls += 1;
                match data {
                    None => Err(E_INVALIDARG.into()),
                    Some(ptr) => {
                        assert!(*size >= HEAP_PTR_SIZE);
                        *size = HEAP_PTR_SIZE;
                        // SAFETY: caller provides a slot of at least `HEAP_PTR_SIZE` bytes matching `*size`.
                        unsafe { ptr.cast::<*mut c_void>().write(fake_ptr) };
                        Ok(())
                    }
                }
            },
            |raw| released.push(raw),
        );
        assert!(is_pooled);
        assert_eq!(calls, 2);
        assert_eq!(released, vec![fake_ptr]);

        // Unpooled case: null-buffer probe rejected with E_INVALIDARG, buffered retry returns NOT_FOUND.
        let mut calls = 0usize;
        let mut released = Vec::new();
        let is_pooled = pooled_with(
            |size, data| {
                calls += 1;
                match data {
                    None => Err(E_INVALIDARG.into()),
                    Some(_) => {
                        *size = 0;
                        Err(DXGI_ERROR_NOT_FOUND.into())
                    }
                }
            },
            |raw| released.push(raw),
        );
        assert!(!is_pooled);
        assert_eq!(calls, 2);
        assert!(released.is_empty());

        // Always-invalid case: E_INVALIDARG on both null and buffered calls.
        let mut calls = 0usize;
        let mut released = Vec::new();
        let is_pooled = pooled_with(
            |_size, _data| {
                calls += 1;
                Err(E_INVALIDARG.into())
            },
            |raw| released.push(raw),
        );
        assert!(!is_pooled);
        assert_eq!(calls, 2);
        assert!(released.is_empty());
    }

    #[test]
    fn pooled_falls_back_when_more_data_omits_required_size() {
        let fake_ptr = std::ptr::without_provenance_mut::<c_void>(0x8765_4321);

        // Pooled case: null-buffer probe returns DXGI_ERROR_MORE_DATA without writing *size.
        let mut calls = 0usize;
        let mut released = Vec::new();
        let is_pooled = pooled_with(
            |size, data| {
                calls += 1;
                match data {
                    None => {
                        *size = 0;
                        Err(DXGI_ERROR_MORE_DATA.into())
                    }
                    Some(ptr) => {
                        assert!(*size >= HEAP_PTR_SIZE);
                        *size = HEAP_PTR_SIZE;
                        // SAFETY: caller provides a slot of at least `HEAP_PTR_SIZE` bytes matching `*size`.
                        unsafe { ptr.cast::<*mut c_void>().write(fake_ptr) };
                        Ok(())
                    }
                }
            },
            |raw| released.push(raw),
        );
        assert!(is_pooled);
        assert_eq!(calls, 2);
        assert_eq!(released, vec![fake_ptr]);

        // Negative control: null-buffer probe returns DXGI_ERROR_MORE_DATA with size 0, retry returns NOT_FOUND.
        let mut calls = 0usize;
        let mut released = Vec::new();
        let is_pooled = pooled_with(
            |size, data| {
                calls += 1;
                match data {
                    None => {
                        *size = 0;
                        Err(DXGI_ERROR_MORE_DATA.into())
                    }
                    Some(_) => Err(DXGI_ERROR_NOT_FOUND.into()),
                }
            },
            |raw| released.push(raw),
        );
        assert!(!is_pooled);
        assert_eq!(calls, 2);
        assert!(released.is_empty());
    }

    #[test]
    fn pooled_skips_buffered_retry_on_direct_answers() {
        for (res, out_size, expected) in [
            (Ok(()), HEAP_PTR_SIZE, true),
            (Err(DXGI_ERROR_MORE_DATA.into()), HEAP_PTR_SIZE, true),
            (Err(DXGI_ERROR_NOT_FOUND.into()), 0, false),
            (Ok(()), 0, false),
            (Ok(()), HEAP_PTR_SIZE / 2, false),
            (Err(DXGI_ERROR_MORE_DATA.into()), HEAP_PTR_SIZE * 2, false),
        ] {
            let mut calls = 0usize;
            let mut released = Vec::new();
            let got = pooled_with(
                |size, data| {
                    calls += 1;
                    assert!(data.is_none(), "unexpected buffered retry");
                    *size = out_size;
                    res.clone()
                },
                |raw| released.push(raw),
            );
            assert_eq!(got, expected);
            assert_eq!(calls, 1);
            assert!(released.is_empty());
        }
    }

    #[test]
    fn heap_of_rejects_mismatched_and_zero_sizes_without_releasing() {
        let valid_ptr = std::ptr::without_provenance_mut::<c_void>(0x0000_0010_0000_1000);
        let sentinel_ptr = std::ptr::without_provenance_mut::<c_void>(0xDEAD_BEEF_CAFE_BABE);

        // Positive control: Ok(()) with exact HEAP_PTR_SIZE and non-null pointer.
        let mut released = Vec::new();
        let got = heap_of_with(
            |size, data| {
                assert_eq!(*size, HEAP_PTR_SIZE);
                let ptr = data.expect("buffered query expected");
                *size = HEAP_PTR_SIZE;
                // SAFETY: caller provides a `HEAP_PTR_SIZE`-byte slot.
                unsafe { ptr.cast::<*mut c_void>().write(valid_ptr) };
                Ok(())
            },
            |raw| released.push(raw),
        );
        assert_eq!(got, Some(valid_ptr as usize));
        assert_eq!(released, vec![valid_ptr]);

        // Truncated Ok(()): writes 4 bytes making raw non-null, reports size = HEAP_PTR_SIZE / 2.
        let mut released = Vec::new();
        let got = heap_of_with(
            |size, data| {
                let ptr = data.expect("buffered query expected");
                assert!(*size >= HEAP_PTR_SIZE / 2);
                *size = HEAP_PTR_SIZE / 2;
                // SAFETY: caller provides a `HEAP_PTR_SIZE`-byte slot; writing 4 bytes fits.
                unsafe { ptr.cast::<u32>().write(0x1234_5678) };
                Ok(())
            },
            |raw| released.push(raw),
        );
        assert_eq!(got, None);
        assert!(released.is_empty());

        // Zero-byte Ok(()): leaves non-null sentinel written while reporting size = 0.
        let mut released = Vec::new();
        let got = heap_of_with(
            |size, data| {
                let ptr = data.expect("buffered query expected");
                *size = 0;
                // SAFETY: caller provides a `HEAP_PTR_SIZE`-byte slot.
                unsafe { ptr.cast::<*mut c_void>().write(sentinel_ptr) };
                Ok(())
            },
            |raw| released.push(raw),
        );
        assert_eq!(got, None);
        assert!(released.is_empty());

        // Oversized Ok(()): reports size = HEAP_PTR_SIZE * 2 with non-null sentinel.
        let mut released = Vec::new();
        let got = heap_of_with(
            |size, data| {
                let ptr = data.expect("buffered query expected");
                *size = HEAP_PTR_SIZE * 2;
                // SAFETY: caller provides a `HEAP_PTR_SIZE`-byte slot.
                unsafe { ptr.cast::<*mut c_void>().write(sentinel_ptr) };
                Ok(())
            },
            |raw| released.push(raw),
        );
        assert_eq!(got, None);
        assert!(released.is_empty());

        // Null pointer with Ok(()) and exact size.
        let mut released = Vec::new();
        let got = heap_of_with(
            |size, data| {
                let _ = data.expect("buffered query expected");
                *size = HEAP_PTR_SIZE;
                Ok(())
            },
            |raw| released.push(raw),
        );
        assert_eq!(got, None);
        assert!(released.is_empty());

        // Error results (DXGI_ERROR_MORE_DATA, E_INVALIDARG, DXGI_ERROR_NOT_FOUND), even if buffer dirtied.
        for (err, out_size) in [
            (DXGI_ERROR_MORE_DATA, HEAP_PTR_SIZE * 2),
            (E_INVALIDARG, 0),
            (DXGI_ERROR_NOT_FOUND, 0),
        ] {
            let mut released = Vec::new();
            let got = heap_of_with(
                |size, data| {
                    let ptr = data.expect("buffered query expected");
                    *size = out_size;
                    // SAFETY: caller provides a `HEAP_PTR_SIZE`-byte slot.
                    unsafe { ptr.cast::<*mut c_void>().write(sentinel_ptr) };
                    Err(err.into())
                },
                |raw| released.push(raw),
            );
            assert_eq!(got, None);
            assert!(released.is_empty());
        }
    }
}

#[cfg(test)]
mod replaced_tests {
    use super::*;

    const POOL: (usize, usize) = (0x1000_0000, 0x2000_0000);
    const ELSEWHERE: (usize, usize) = (0x5000_0000, 0x6000_0000);

    /// A state with a layout per (range, placement); no heaps.
    fn laid_out(layouts: &[((usize, usize), u64)]) -> State {
        let layout = |&(range, placement): &_| Layout {
            id: 0,
            range,
            placement,
            heaps: Vec::new(),
            places: HashMap::new(),
            excluded: HashSet::new(),
        };
        State { layouts: layouts.iter().map(layout).collect(), ..Default::default() }
    }

    fn placements(s: &State) -> (Vec<u64>, Vec<u64>) {
        (s.layouts.iter().map(|l| l.placement).collect(), s.replaced.iter().map(|r| r.placement).collect())
    }

    fn with_owner() -> State {
        let mut s = laid_out(&[(POOL, 1)]);
        s.layouts[0].places.insert(
            POOL.0,
            Place { heap: 0, offset: 0, size: 1, has_overlap: false, desc: buffer_desc(1) },
        );
        s.objects.insert(10, (POOL.0, 1));
        s
    }

    /// Whether layout `r` waits for the look that follows its last title
    /// object's release, due at once.
    fn released(r: &Replaced) -> bool {
        matches!(r.eviction, Eviction::Released) && r.due == 0
    }

    /// A submission's look at the slots begins at `now`: the placements of
    /// the replaced layouts it looks at.
    fn begin(s: &mut State, now: u64) -> Vec<u64> {
        let placements = s.replaced.iter().filter(|r| r.due <= now).map(|r| r.placement).collect();
        s.due(now);
        placements
    }

    /// The look `begun` ends at `now`, no slot having let go and `left`
    /// resources still placed in each layout: the layouts let go, and the
    /// heaps handed to retirement for eviction.
    fn end(s: &mut State, now: u64, begun: &[u64], left: usize) -> (Vec<Ended>, Vec<Heaps>) {
        let Looked { ended, evict } = s.looked(now, |r| begun.contains(&r.placement).then_some(0), |_| left);
        (ended, evict)
    }

    const WAIT: std::time::Duration = std::time::Duration::from_secs(10);

    /// A state with one member, a buffer of one page at the pool's start.
    fn one_member() -> Mutex<Option<State>> {
        let mut s = laid_out(&[]);
        s.objects.insert(10, (POOL.0, 1));
        s.members.insert(
            POOL.0,
            Member { object: 10, end: POOL.0 + PAGE, desc: buffer_desc(PAGE as u64), casts: Box::default(), initial_layout: 0 },
        );
        Mutex::new(Some(s))
    }

    /// That member's layout, of placement 1, in a heap of its own.
    fn its_layout() -> Layout {
        // SAFETY: the mock answers the calls every object has; no other is made.
        let heap = unsafe { ID3D12Heap::from_raw(crate::host::pix_test_support::mock_resource().into_raw()) };
        let place = Place { heap: 0, offset: 3 << 16, size: 1, has_overlap: false, desc: buffer_desc(PAGE as u64) };
        Layout {
            id: 77,
            range: POOL,
            placement: 1,
            heaps: vec![heap],
            places: HashMap::from([(POOL.0, place)]),
            excluded: HashSet::new(),
        }
    }

    /// Asks for the member's place, a layout made with `lay`: its offset.
    fn ask(
        state: &Mutex<Option<State>>,
        made: &Condvar,
        apart: bool,
        lay: impl FnOnce(&BTreeMap<usize, Member>) -> Result<Layout, Why>,
    ) -> Option<u64> {
        ask_at((state, made), (1, 1), &[POOL], apart, lay)
    }

    /// [`ask`] of placement `of` while the title is at placement `now`, with
    /// the reservations `live`.
    fn ask_at(
        (state, made): (&Mutex<Option<State>>, &Condvar),
        (of, now): (u64, u64),
        live: &[(usize, usize)],
        apart: bool,
        lay: impl FnOnce(&BTreeMap<usize, Member>) -> Result<Layout, Why>,
    ) -> Option<u64> {
        let desc = buffer_desc(PAGE as u64);
        place_in((state, made), (POOL.0, &desc), (POOL, of), apart, || (now, live.to_vec()), lay)
            .place
            .map(|(_, span, _)| span.offset)
    }

    /// The title places the pool again, and the new placement's layout is made
    /// or refused while a thread of the world before waits with its ask: that
    /// thread makes no second heap and takes nothing back.
    #[test]
    fn an_ask_that_waited_out_its_world_leaves_the_next_one_alone() {
        for refused in [true, false] {
            let (state, made) = (one_member(), Condvar::new());
            let (state, made) = (&state, &made);
            let (begun, has_begun) = std::sync::mpsc::channel();
            let (go_on, may_go_on) = std::sync::mpsc::channel::<()>();
            std::thread::scope(|t| {
                let newer = t.spawn(move || {
                    ask_at((state, made), (2, 2), &[POOL], true, |_| {
                        begun.send(()).unwrap();
                        may_go_on.recv_timeout(WAIT).unwrap();
                        if refused { Err(Why::Room) } else { Ok(Layout { placement: 2, ..its_layout() }) }
                    })
                });
                has_begun.recv_timeout(WAIT).unwrap();
                let older = t.spawn(move || {
                    ask_at((state, made), (1, 2), &[POOL], true, |_| unreachable!("a second heap, for a world that ended"))
                });
                std::thread::sleep(std::time::Duration::from_millis(30));
                go_on.send(()).unwrap();
                assert_eq!(newer.join().unwrap(), (!refused).then_some(3 << 16));
                assert_eq!(older.join().expect("no making"), None);
            });
            let g = state.lock().unwrap();
            let s = g.as_ref().unwrap();
            assert_eq!(placements(s), (if refused { vec![] } else { vec![2] }, vec![]));
            assert_eq!(s.refused, if refused { vec![(POOL.0, POOL.1, 2)] } else { vec![] });
        }
        // The reservation is gone, no other made yet.
        let (state, made) = (one_member(), Condvar::new());
        assert_eq!(ask_at((&state, &made), (1, 1), &[ELSEWHERE], true, |_| unreachable!("no reservation")), None);
    }

    /// The layouts a making replaced are let go of though it unwinds, with the
    /// lock let go or held.
    #[test]
    fn a_making_that_unwinds_lets_go_of_what_it_replaced() {
        for (apart, id) in [(true, 0x10c5_0001), (false, 0x10c5_0002)] {
            let (state, made) = (one_member(), Condvar::new());
            {
                let mut g = state.lock().unwrap();
                let s = g.as_mut().unwrap();
                s.layouts = laid_out(&[(ELSEWHERE, 0)]).layouts;
                s.layouts[0].id = id;
            }
            let handed = HANDED.load(Relaxed);
            let (state, made) = (&state, &made);
            std::thread::scope(|t| {
                let unwinds = t.spawn(move || ask(state, made, apart, |_| panic!("test: a making that unwinds")));
                assert!(unwinds.join().is_err());
            });
            let queued = RETIRE_QUEUE.lock().unwrap_or_else(|e| e.into_inner()).entries.iter().any(|e| e.pool_id == id);
            assert!(queued, "its slots are never cleaned, apart {apart}");
            assert!(HANDED.load(Relaxed) > handed, "its heaps are never evicted, apart {apart}");
            // (Held over the panic, the lock is poisoned; ours are taken all the same.)
            assert!(!state.lock().unwrap_or_else(|e| e.into_inner()).as_ref().unwrap().making);
        }
    }

    /// A sweep that waited for the lock while the title placed the pool again
    /// and the layout was made goes by the pool as it is then.
    #[test]
    fn a_sweep_that_waited_leaves_the_newer_layout() {
        let state = Mutex::new(Some(laid_out(&[])));
        let world = Mutex::new((1u64, vec![POOL]));
        std::thread::scope(|t| {
            let mut g = state.lock().unwrap();
            let sweep = t.spawn(|| retire_stale_in(&state, || world.lock().unwrap().clone()));
            std::thread::sleep(std::time::Duration::from_millis(100));
            *world.lock().unwrap() = (2, vec![ELSEWHERE]);
            let s = g.as_mut().unwrap();
            s.layouts = laid_out(&[(ELSEWHERE, 2)]).layouts;
            s.refused.push((ELSEWHERE.0, ELSEWHERE.1, 2));
            drop(g);
            sweep.join().unwrap();
        });
        let g = state.lock().unwrap();
        let s = g.as_ref().unwrap();
        assert_eq!(placements(s), (vec![2], vec![]));
        assert_eq!(s.refused.len(), 1);
    }

    /// While a layout is made the title releases objects and a submission
    /// looks at the replaced ones; a second thread that asks for a place takes
    /// it from that layout.
    #[test]
    fn a_layout_is_made_with_the_pools_lock_free_and_once_for_all_who_ask() {
        let (state, made, makings) = (one_member(), Condvar::new(), AtomicUsize::new(0));
        let (state, made, makings) = (&state, &made, &makings);
        let (begun, has_begun) = std::sync::mpsc::channel();
        let (go_on, may_go_on) = std::sync::mpsc::channel::<()>();
        std::thread::scope(|t| {
            let first = t.spawn(move || {
                ask(state, made, true, |members| {
                    makings.fetch_add(1, Relaxed);
                    assert_eq!(members.len(), 1);
                    begun.send(()).unwrap();
                    may_go_on.recv_timeout(WAIT).unwrap();
                    Ok(its_layout())
                })
            });
            has_begun.recv_timeout(WAIT).unwrap();
            {
                let mut g = state.lock().unwrap();
                let s = g.as_mut().unwrap();
                assert!(s.making && s.due(0).is_empty());
                assert!(!s.gone(10, POOL.0));
            }
            let second = t.spawn(move || {
                ask(state, made, true, |_| {
                    makings.fetch_add(1, Relaxed);
                    Ok(its_layout())
                })
            });
            // Time for it to come to the wait (the answers are the same if not).
            std::thread::sleep(std::time::Duration::from_millis(30));
            go_on.send(()).unwrap();
            assert_eq!(first.join().unwrap(), Some(3 << 16));
            assert_eq!(second.join().unwrap(), Some(3 << 16));
        });
        assert_eq!(makings.load(Relaxed), 1);
        assert!(!state.lock().unwrap().as_ref().unwrap().making);
        // As before, under the lock: the same answer.
        let state = one_member();
        assert_eq!(ask(&state, made, false, |_| Ok(its_layout())), Some(3 << 16));
    }

    /// A making that found the table of pages busy, or did not come back at
    /// all, leaves the next to whoever waited; one refused is not tried again.
    #[test]
    fn a_failed_making_of_a_layout_wakes_the_next() {
        let (state, made) = (one_member(), Condvar::new());
        let (state, made) = (&state, &made);
        for unwinds in [false, true] {
            let (begun, has_begun) = std::sync::mpsc::channel();
            let (go_on, may_go_on) = std::sync::mpsc::channel::<()>();
            std::thread::scope(|t| {
                let first = t.spawn(move || {
                    ask(state, made, true, |_| {
                        begun.send(()).unwrap();
                        may_go_on.recv_timeout(WAIT).unwrap();
                        assert!(!unwinds, "test: a making that unwinds");
                        Err(Why::Busy)
                    })
                });
                has_begun.recv_timeout(WAIT).unwrap();
                let second = t.spawn(move || ask(state, made, true, |_| Ok(its_layout())));
                std::thread::sleep(std::time::Duration::from_millis(30));
                go_on.send(()).unwrap();
                match first.join() {
                    Ok(place) => assert!(!unwinds && place.is_none()),
                    Err(_) => assert!(unwinds),
                }
                assert_eq!(second.join().unwrap(), Some(3 << 16));
            });
            state.lock().unwrap().as_mut().unwrap().layouts.clear();
        }
        assert_eq!(ask(state, made, true, |_| Err(Why::Room)), None);
        assert_eq!(ask(state, made, true, |_| unreachable!("refused for this placement")), None);
    }

    /// The title places the pool again while a layout is made: the layout
    /// stands for the placement before, and is replaced by the next look, its
    /// heap handed on at once since no title object outlived it.
    #[test]
    fn a_layout_whose_world_ended_while_it_was_made_is_replaced() {
        let (state, made) = (one_member(), Condvar::new());
        let place = ask(&state, &made, true, |_| {
            let mut g = state.lock().unwrap();
            let s = g.as_mut().unwrap();
            assert!(!s.gone(10, POOL.0));
            assert!(s.replace(2, &[ELSEWHERE]).0.is_empty());
            Ok(its_layout())
        });
        assert_eq!(place, Some(3 << 16), "the ask was of that placement");
        let mut g = state.lock().unwrap();
        let s = g.as_mut().unwrap();
        assert_eq!(placements(s), (vec![1], vec![]));
        let (ids, due) = s.replace(2, &[ELSEWHERE]);
        assert_eq!((ids, due.len()), (vec![77], 1));
        assert_eq!(placements(s), (vec![], vec![1]));
    }

    /// The line of what holds a replaced layout tells the textures lists
    /// hold from the rest.
    #[test]
    fn the_line_of_a_layout_still_held_tells_who_holds_it() {
        let text = held_text(7, 5, &[(1, 1), (2, 0)], (3, 40), "0x10 (format 28, layout None, 1 + 1)");
        assert!(text.contains("placement 7: 2 of the 5 resources"), "{text}");
        assert!(text.contains("(3 holds; 1 of them by lists alone"), "{text}");
        assert!(text.contains("3 are buffers or held by views alone; 3 ended"), "{text}");
        assert!(text.contains("made live 40 lists ago; the first"), "{text}");
        assert!(text.ends_with("other references): 0x10 (format 28, layout None, 1 + 1)"), "{text}");
        let none = held_text(7, 5, &[], (0, 0), "");
        assert!(none.contains("5 are buffers or held by views alone"), "{none}");
        assert!(none.ends_with("made live 0 lists ago"), "{none}");
    }

    /// Lists are asked to let go of a layout only after some looks, and never
    /// while a title object of it lives.
    #[test]
    fn a_layout_is_left_behind_only_once_the_title_released_it() {
        let mut s = with_owner();
        s.layouts[0].id = 5;
        s.replace(2, &[POOL]);
        let look = |s: &mut State, now: u64| {
            let begun = begin(s, now);
            let _ = end(s, now, &begun, 9);
        };
        for i in 0..4 {
            look(&mut s, i * 100_000);
        }
        assert_eq!(s.left_behind(), Vec::<u64>::new(), "the title still has an object of it");
        assert!(s.gone(10, POOL.0));
        look(&mut s, 500_000);
        assert_eq!(s.left_behind(), [5], "released, and looked at since");

        let mut s = laid_out(&[(POOL, 1)]);
        s.layouts[0].id = 6;
        s.replace(2, &[POOL]);
        look(&mut s, 0);
        look(&mut s, 100_000);
        assert_eq!(s.left_behind(), Vec::<u64>::new(), "submissions may still hold it");
        look(&mut s, 200_000);
        assert_eq!(s.left_behind(), [6]);
    }

    /// The layouts keep their id when they are replaced: what holds one is
    /// looked for by it.
    #[test]
    fn a_replaced_layout_keeps_its_id() {
        let mut s = laid_out(&[(POOL, 1)]);
        s.layouts[0].id = 41;
        s.replace(2, &[POOL]);
        assert_eq!(s.replaced[0].id, 41);
    }

    /// While a title object of a replaced layout lives, its slot may show it:
    /// looks keep the heaps. Its release evicts nothing by itself; the next
    /// look, due at once, lets go of what slots still showed and only then
    /// hands the heaps to retirement, once.
    #[test]
    fn the_last_release_evicts_only_after_the_next_look() {
        let mut s = with_owner();
        assert!(s.replace(2, &[POOL]).1.is_empty(), "an owner lives: nothing is evicted at the replacement");
        let heaps = s.replaced[0].heaps.clone();
        let begun = begin(&mut s, 0);
        assert_eq!(begun, [1]);
        assert!(end(&mut s, 0, &begun, 1).1.is_empty(), "the owner lives");

        assert!(s.gone(10, POOL.0), "the last release makes a look due");
        assert!(released(&s.replaced[0]), "the release hands nothing over: the next look does");
        let now = 1;
        let begun = begin(&mut s, now);
        assert_eq!(begun, [1], "a look is due at once after the last release");
        let (ended, evicted) = end(&mut s, now, &begun, 1);
        assert!(ended.is_empty(), "a resource is still placed in it");
        assert_eq!(evicted.len(), 1);
        assert!(Arc::ptr_eq(&evicted[0], &heaps));

        let now = s.replaced[0].due;
        let begun = begin(&mut s, now);
        assert_eq!(begun, [1]);
        assert!(end(&mut s, now, &begun, 1).1.is_empty(), "evicted once");
    }

    /// A look that began while the owner lived kept its slots: a release
    /// before it ends waits for the next look.
    #[test]
    fn a_release_during_a_look_evicts_after_the_next_one() {
        let mut s = with_owner();
        assert!(s.replace(2, &[POOL]).1.is_empty());
        let heaps = s.replaced[0].heaps.clone();
        let begun = begin(&mut s, 0);
        assert_eq!(begun, [1]);
        assert!(s.gone(10, POOL.0), "the last release makes a look due");
        assert!(end(&mut s, 0, &begun, 1).1.is_empty(), "the look began while the owner lived");
        assert!(released(&s.replaced[0]), "still waiting for a look begun after the release");

        let begun = begin(&mut s, 0);
        assert_eq!(begun, [1], "a look is still due at once");
        let evicted = end(&mut s, 0, &begun, 1).1;
        assert_eq!(evicted.len(), 1);
        assert!(Arc::ptr_eq(&evicted[0], &heaps));
    }

    /// A layout no title object outlived is handed to retirement at its
    /// replacement, and no look hands it again.
    #[test]
    fn a_layout_without_owners_is_evicted_once_at_its_replacement() {
        let mut s = laid_out(&[(POOL, 1)]);
        let (_, due) = s.replace(2, &[POOL]);
        assert_eq!(due.len(), 1);
        assert!(Arc::ptr_eq(&due[0], &s.replaced[0].heaps));
        let mut now = 0;
        for _ in 0..LOOKS {
            let begun = begin(&mut s, now);
            assert_eq!(begun, [1]);
            assert!(end(&mut s, now, &begun, 1).1.is_empty());
            now = s.replaced.first().map_or(now, |r| r.due);
        }
        assert!(s.replaced.is_empty(), "let go after its last look");
    }

    #[test]
    fn only_freed_and_older_layouts_are_scheduled_once() {
        let mut s = laid_out(&[(POOL, 1), (ELSEWHERE, 2), (POOL, 2), (POOL, 3)]);
        let (_, due) = s.replace(2, &[POOL]);
        assert_eq!(placements(&s), (vec![2, 3], vec![1, 2]));
        assert_eq!(due.len(), 2);
        assert!(Arc::ptr_eq(&due[0], &s.replaced[0].heaps));
        assert!(Arc::ptr_eq(&due[1], &s.replaced[1].heaps));
        assert!(s.replace(2, &[POOL]).1.is_empty());
    }

    #[test]
    fn a_live_object_keeps_its_old_heap_resident_across_address_reuse() {
        let mut s = with_owner();
        s.layouts.extend(laid_out(&[(POOL, 2)]).layouts);
        s.objects.insert(11, (POOL.0, 1));
        s.objects.insert(12, (POOL.0, 2));
        assert!(s.replace(2, &[POOL]).1.is_empty());
        assert!(!s.gone(10, POOL.0), "object 11 of the old placement lives: no look is due");
        let begun = begin(&mut s, 0);
        assert!(end(&mut s, 0, &begun, 1).1.is_empty(), "object 11 of the old placement lives");
        assert!(s.gone(11, POOL.0), "the last of the old placement's objects makes a look due");
        let begun = begin(&mut s, 0);
        let due = end(&mut s, 0, &begun, 1).1;
        assert_eq!(due.len(), 1);
        assert!(Arc::ptr_eq(&due[0], &s.replaced[0].heaps));
        // Object 12 is of the new placement.
        assert!(!s.gone(12, POOL.0));
        assert_eq!(placements(&s), (vec![2], vec![1]));
    }

    #[test]
    fn a_member_without_a_host_copy_does_not_pin_unused_heaps() {
        let mut s = with_owner();
        assert!(s.replace(2, &[POOL]).1.is_empty());
        assert!(matches!(&s.replaced[0].eviction, Eviction::Owners(owners) if owners.contains(&10)));
        assert_eq!(s.ended(|_| 0).len(), 1);
        assert!(s.replaced.is_empty());
        assert!(!s.gone(10, POOL.0), "no look is due for a layout let go of");
    }

    /// A replaced layout whose lists have run is looked at once more, by the
    /// submission that waits for the card, while its title object lives: what
    /// slots show of the object is kept, and nothing is evicted. The looks
    /// after it come as often and as late as without it.
    #[test]
    fn a_settled_layout_is_looked_at_once_more_beside_its_looks() {
        let mut s = with_owner();
        s.layouts[0].id = 5;
        s.replace(2, &[POOL]);
        let begun = begin(&mut s, 0);
        assert!(end(&mut s, 0, &begun, 1).1.is_empty());
        assert!(begin(&mut s, 60).is_empty(), "the second look is not due yet");

        assert_eq!(s.look_again(&[4, 5]), 1);
        let begun = begin(&mut s, 60);
        assert_eq!(begun, [1]);
        assert!(end(&mut s, 60, &begun, 1).1.is_empty(), "the owner lives");
        assert_eq!((s.replaced[0].looks, s.replaced[0].due), (1, 60 + LOOK_AGAIN_MS));

        // Released before the extra look: that one evicts.
        assert!(s.gone(10, POOL.0));
        assert_eq!(s.look_again(&[5]), 1);
        let begun = begin(&mut s, 61);
        assert_eq!(end(&mut s, 61, &begun, 1).1.len(), 1);
        assert_eq!(s.look_again(&[4]), 0, "a layout that is not here");
    }

    /// After the last of its looks, a layout whose title object still lives
    /// is no longer looked at, but kept: the release brings one more look,
    /// and the heaps are evicted after it.
    #[test]
    fn a_release_after_the_last_look_evicts_after_one_more() {
        let mut s = with_owner();
        assert!(s.replace(2, &[POOL]).1.is_empty());
        let heaps = s.replaced[0].heaps.clone();
        let mut now = 0;
        for _ in 0..LOOKS {
            now = s.replaced[0].due;
            let begun = begin(&mut s, now);
            assert!(end(&mut s, now, &begun, 1).1.is_empty(), "the owner lives");
        }
        assert!(begin(&mut s, u64::MAX - 1).is_empty(), "no look after the last, however late");

        assert!(s.gone(10, POOL.0), "the release makes a look due again");
        assert!(released(&s.replaced[0]));
        let now = now + 1;
        let begun = begin(&mut s, now);
        assert_eq!(begun, [1], "the release brings a look");
        let (ended, evicted) = end(&mut s, now, &begun, 1);
        assert_eq!(evicted.len(), 1);
        assert!(Arc::ptr_eq(&evicted[0], &heaps));
        assert_eq!(ended.iter().map(|e| (e.layout.placement, e.layout.looks)).collect::<Vec<_>>(), [(1, LOOKS + 1)]);
        assert!(s.replaced.is_empty());
    }

    #[test]
    fn eviction_skips_empty_batches_and_tolerates_driver_failure() {
        use windows::Win32::Foundation::E_NOTIMPL;
        let mut calls = Vec::new();
        let mut driver = |heaps: &[u32]| {
            calls.push(heaps.to_vec());
            if heaps == [1, 2] { Err(E_NOTIMPL.into()) } else { Ok(()) }
        };
        assert!(!evict(&[], &mut driver));
        assert!(!evict(&[1, 2], &mut driver));
        assert!(evict(&[3], &mut driver));
        assert_eq!(calls, [vec![1, 2], vec![3]]);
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
        assert!(s.looked(500, |_| Some(2), |_| 1).ended.is_empty());
        assert_eq!((s.replaced[0].slots, s.replaced[0].looks, s.replaced[0].due), (2, 1, 500 + LOOK_AGAIN_MS));
        let ended = s.looked(1500, |_| Some(1), |_| 0).ended;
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
            assert!(s.looked(now, of_first, |_| 1).ended.is_empty(), "look {look}");
            assert_eq!(s.replaced[0].due, now + look * LOOK_AGAIN_MS);
            now = s.replaced[0].due;
        }
        assert_eq!(now, 45_000);
        let ended = s.looked(now, of_first, |_| 1).ended;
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
    // Before anyone has the resource: a view slot that shows it is marked.
    crate::descriptor::host::note_placed(resource.as_raw() as usize);
    let bytes = pool_id.to_le_bytes();
    // SAFETY: plain 8-byte private data copy onto a live D3D12 resource.
    if let Err(e) = unsafe { resource.SetPrivateData(&POOL_ID_KEY, bytes.len() as u32, Some(bytes.as_ptr().cast())) } {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(error = %e, "alias pool: could not tag placed resource with pool id (said once)"));
    }
    true
}

/// Tags `resource` as one placed in layout `pool_id`, as [`hold_in_pool`]
/// does.
#[cfg(test)]
pub(crate) fn tag_for_test(resource: &ID3D12Resource, pool_id: u64) {
    crate::descriptor::host::note_placed(resource.as_raw() as usize);
    let bytes = pool_id.to_le_bytes();
    // SAFETY: plain 8-byte private data copy onto a live D3D12 resource.
    unsafe { resource.SetPrivateData(&POOL_ID_KEY, bytes.len() as u32, Some(bytes.as_ptr().cast())) }
        .expect("a live resource takes private data");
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

fn lookup_place(layout: &Layout, address: usize, desc: &D3D12_RESOURCE_DESC) -> Option<(ID3D12Heap, PoolSpan, u64)> {
    if layout.excluded.contains(&address) {
        return None;
    }
    match layout.places.get(&address) {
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
            place.desc.Alignment,
        )),
    }
}

fn place(address: usize, desc: &D3D12_RESOURCE_DESC) -> Option<(ID3D12Heap, PoolSpan, u64)> {
    let range = crate::regions::pool_range_of(address)?;
    crate::over_loads::world_loads(false);
    if !crate::cardmem::share_pool()
        && !crate::cardmem::may_share_by_need()
        && !crate::cardmem::may_share_by_commit()
    {
        return None;
    }
    let placement = crate::regions::pool_placements();
    // A cold cache or a failed previous probe can enter the driver. Keep it outside STATE.
    let one_heap = crate::host::host()?
        .options()
        .is_some_and(|options| options.ResourceHeapTier.0 >= D3D12_RESOURCE_HEAP_TIER_2.0);
    let Answer { place, laid_out: laid_out_new_pool, textures: precreate_pool } = place_in(
        (&STATE, &LAID_OUT_NOW),
        (address, desc),
        (range, placement),
        crate::perf_flags::pool_make_apart(),
        pool_now,
        |members| lay_out(members, range, placement, one_heap),
    );
    if !precreate_pool.is_empty() {
        crate::alloc_bg::enqueue_tex_objs_pool(&precreate_pool);
    }
    if laid_out_new_pool {
        crate::over_loads::world_loads(true);
    }
    place
}

/// What [`place_in`] found, and what [`place`] does behind it with no lock
/// held.
#[derive(Default)]
struct Answer {
    place: Option<(ID3D12Heap, PoolSpan, u64)>,
    /// This ask made the layout; the title's textures placed in it, to be
    /// made ahead.
    laid_out: bool,
    textures: Vec<usize>,
}

/// The making of a layout under way ([`State::making`]). Over when dropped, on
/// the way out of a panic too: whoever waits for it asks again.
struct Making<'a> {
    state: &'a Mutex<Option<State>>,
    made: &'a Condvar,
}

impl Drop for Making<'_> {
    fn drop(&mut self) {
        if let Some(s) = self.state.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            s.making = false;
        }
        self.made.notify_all();
    }
}

/// The place of the member at `address`, of host description `desc`, in the
/// layout of reservation `range`'s placement `placement`; made with `lay` if
/// there is none yet. `now`: [`pool_now`], asked with the lock held.
///
/// `None` for an ask whose placement is over by the time it has the lock (it
/// may have waited for the making of the next one): it changes nothing. Its
/// texture is of the world that ended and has memory of its own; a layout for
/// it would be a second heap of that size, and would take back what was noted
/// of the newer placement.
///
/// `apart` (`XIAOHU_POOL_MAKE_APART`): the layout is made with the lock let go,
/// from the members as they were when its making began. Packing them and the
/// heap (764 MB on a 12 GB card) take some 20 ms, and meanwhile a submission
/// looks at the replaced layouts and the title makes and releases resources.
/// One layout is made at a time, whatever it is of (whether the pool shares by
/// need is settled by the first, `crate::cardmem::share_pool_of`): another
/// thread that asks for a place waits, and takes it from the layout made, or
/// makes one itself where that failed. A member the title makes meanwhile is
/// one made after the layout, as it was when it waited for the lock. If the
/// title places the pool again meanwhile, the layout stands for the placement
/// before and the next submission replaces it ([`State::publish`],
/// [`replaced_due`]).
fn place_in(
    (state, made): (&Mutex<Option<State>>, &Condvar),
    (address, desc): (usize, &D3D12_RESOURCE_DESC),
    (range, placement): ((usize, usize), u64),
    apart: bool,
    now: impl FnOnce() -> (u64, Vec<(usize, usize)>),
    lay: impl FnOnce(&BTreeMap<usize, Member>) -> Result<Layout, Why>,
) -> Answer {
    let mut let_go = LetGo::default();
    let lock = || state.lock().unwrap_or_else(|e| e.into_inner());
    let mut g = lock();
    loop {
        let Some(s) = g.as_ref() else { return Answer::default() };
        if let Some(layout) = s.layouts.iter().find(|l| l.range == range && l.placement == placement) {
            return Answer { place: lookup_place(layout, address, desc), ..Answer::default() };
        }
        if !s.making {
            break;
        }
        g = made.wait(g).unwrap_or_else(|e| e.into_inner());
    }
    let Some(s) = g.as_mut() else { return Answer::default() };
    // What the ask was decided on was read before the wait: asked again.
    let (latest, live) = now();
    if latest != placement || !live.contains(&range) {
        return Answer::default();
    }
    // The layouts of placements before this one, and of reservations the
    // title freed, are replaced: a submission has their heaps let go and
    // retired-pool descriptor cleanup clears stale slots.
    (let_go.ids, let_go.heaps) = s.catch_up(placement, &live);
    if s.refused.contains(&(range.0, range.1, placement)) {
        return Answer::default();
    }
    if !apart {
        let laid = lay(&s.members);
        return s.laid((range, placement), (address, desc), laid);
    }
    let members: BTreeMap<usize, Member> =
        s.members.range(range.0..range.1).map(|(&at, m)| (at, m.clone())).collect();
    s.making = true;
    drop(g);
    let making = Making { state, made };
    let laid = lay(&members);
    // In place before the making is over: nobody finds neither.
    let answer = lock().as_mut().map_or_else(Answer::default, |s| s.laid((range, placement), (address, desc), laid));
    drop(making);
    answer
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

/// Whether a host texture description qualifies to probe D3D12's 4 KiB
/// small-resource placement alignment (`D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT`).
/// Shares the mip0 tile pre-screen with `texheap` / `d3d12ma/shim.cpp` so
/// oversized mip0 textures never trigger rejected 4 KiB driver queries.
fn small_tex_align_eligible(desc: &D3D12_RESOURCE_DESC, default_size: u64) -> bool {
    default_size <= SMALL_MOST && crate::texheap::mip0_fits_small(desc) != 0
}

/// Resolves `(size, alignment, desc_alignment, bytes_saved)` for an alias-pool
/// texture given its default allocation `(default_size, default_align)` and,
/// when `small_align_on` is enabled and the texture is eligible, the probed
/// 4 KiB allocation `(small_size, small_align)`.
fn choose_pool_texture_alloc(
    desc: &D3D12_RESOURCE_DESC,
    default_size: u64,
    default_align: u64,
    small_align_on: bool,
    probe_small: impl FnOnce() -> Option<(u64, u64)>,
) -> (u64, u64, u64, u64) {
    let base_align = default_align.max(PAGE as u64);
    if small_align_on
        && small_tex_align_eligible(desc, default_size)
        && let Some((small_size, small_align)) = probe_small()
        && small_size != u64::MAX
        && small_align == SMALL_ALIGN
        && small_size < default_size
    {
        return (small_size, SMALL_ALIGN, SMALL_ALIGN, default_size - small_size);
    }
    (default_size, base_align, desc.Alignment, 0)
}

// Number of member bits stored in each row word.
const SHARE_WORD_BITS: usize = u64::BITS as usize;

/// Row-major symmetric bitset representing which pairs of pool members may overlap.
struct ShareBits {
    words_per_row: usize,
    bits: Vec<u64>,
}

impl ShareBits {
    fn new(members: usize) -> Self {
        let words_per_row = members.div_ceil(SHARE_WORD_BITS);
        Self { words_per_row, bits: vec![0u64; members * words_per_row] }
    }

    #[inline]
    fn set_pair(&mut self, i: usize, j: usize) {
        if i == j {
            return;
        }
        self.bits[i * self.words_per_row + j / SHARE_WORD_BITS] |= 1u64 << (j % SHARE_WORD_BITS);
        self.bits[j * self.words_per_row + i / SHARE_WORD_BITS] |= 1u64 << (i % SHARE_WORD_BITS);
    }

    #[cfg(test)]
    #[inline]
    fn clear_pair(&mut self, i: usize, j: usize) {
        if i == j {
            return;
        }
        self.bits[i * self.words_per_row + j / SHARE_WORD_BITS] &= !(1u64 << (j % SHARE_WORD_BITS));
        self.bits[j * self.words_per_row + i / SHARE_WORD_BITS] &= !(1u64 << (i % SHARE_WORD_BITS));
    }

    #[inline]
    fn row(&self, i: usize) -> &[u64] {
        &self.bits[i * self.words_per_row..(i + 1) * self.words_per_row]
    }

    #[inline]
    fn row_has(row: &[u64], j: usize) -> bool {
        (row[j / SHARE_WORD_BITS] & (1u64 << (j % SHARE_WORD_BITS))) != 0
    }

    #[inline]
    fn get(&self, i: usize, j: usize) -> bool {
        Self::row_has(self.row(i), j)
    }
}

/// Build the direct shared-page relation as row-major bits.
#[allow(dead_code)]
fn page_share_bits<'a>(members: usize, groups: impl Iterator<Item = &'a [usize]>) -> Vec<u64> {
    let words_per_row = members.div_ceil(SHARE_WORD_BITS);
    let mut shares = vec![0; members * words_per_row];
    // Reuse a sparse page mask; each member row touches only words used by that page.
    let mut group_mask = vec![0u64; words_per_row];
    let mut touched_words = Vec::new();
    for group in groups {
        for &member in group {
            debug_assert!(member < members);
            let word = member / SHARE_WORD_BITS;
            if group_mask[word] == 0 {
                touched_words.push(word);
            }
            group_mask[word] |= 1u64 << (member % SHARE_WORD_BITS);
        }
        for &member in group {
            let row = &mut shares[member * words_per_row..(member + 1) * words_per_row];
            for &word in &touched_words {
                row[word] |= group_mask[word];
            }
            row[member / SHARE_WORD_BITS] &= !(1u64 << (member % SHARE_WORD_BITS));
        }
        for &word in &touched_words {
            group_mask[word] = 0;
        }
        touched_words.clear();
    }
    shares
}
/// The layout of reservation `range`, the pool's `placement`th, for
/// `members` (module comment).
fn lay_out(
    members: &BTreeMap<usize, Member>,
    range: (usize, usize),
    placement: u64,
    one_heap: bool,
) -> Result<Layout, Why> {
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
        initial_layout: u32,
        size: u64,
        alignment: u64,
        heap: usize,
    }
    let small_align_on = crate::perf_flags::small_tex_align();
    let mut small_aligned_count = 0u64;
    let mut small_saved_bytes = 0u64;
    let mut ones: Vec<One> = Vec::new();
    let mut phys_hints: Vec<(u32, u64)> = Vec::new();
    let mut section_ids: HashMap<usize, u32> = HashMap::new();
    let mut by_page: HashMap<[usize; 2], Vec<usize>> = HashMap::new();
    // Persistent textures excluded from alias-pool heap placement so they get
    // lazy committed memory of their own on first use (never sharing bytes with
    // transient targets and costing 0 MB if never materialized).
    let mut excluded_info: Vec<(usize, D3D12_RESOURCE_DESC, u32, u64, &'static str)> = Vec::new();
    let mut excluded_addrs: HashSet<usize> = HashSet::new();
    for (&address, m) in members.range(range.0..range.1) {
        // One the title gave no pages has no memory of the pool's.
        if let Some(reason) = persistent_exclusion_reason(&m.desc, m.initial_layout) {
            if under(address, m.end).next().is_none() {
                continue;
            }
            // SAFETY: a plain query on a live device.
            let info = unsafe { host.device.GetResourceAllocationInfo(0, &[m.desc]) };
            let castable = castable_info(host, &m.desc, &m.casts);
            let size = if info.SizeInBytes == u64::MAX {
                m.end.saturating_sub(address) as u64
            } else {
                info.SizeInBytes.max(castable.map_or(0, |c| c.0))
            };
            excluded_addrs.insert(address);
            excluded_info.push((address, m.desc, m.initial_layout, size, reason));
            continue;
        }
        let idx = ones.len();
        let mut any = false;
        let mut min_hint = (u32::MAX, u64::MAX);
        for page in under(address, m.end) {
            let entry = by_page.entry(page).or_default();
            if entry.last().copied() != Some(idx) {
                entry.push(idx);
            }
            let next_sec = section_ids.len() as u32;
            let sec = *section_ids.entry(page[0]).or_insert(next_sec);
            let hint = (sec, page[1] as u64);
            if hint < min_hint {
                min_hint = hint;
            }
            any = true;
        }
        if !any {
            continue;
        }
        let mut one_desc = m.desc;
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
            let default_size = info.SizeInBytes.max(castable.map_or(0, |c| c.0));
            let default_align = info.Alignment.max(castable.map_or(0, |c| c.1));
            let (size, alignment, desc_align, saved) = choose_pool_texture_alloc(
                &m.desc,
                default_size,
                default_align,
                small_align_on,
                || {
                    let small_desc = D3D12_RESOURCE_DESC { Alignment: SMALL_ALIGN, ..m.desc };
                    // SAFETY: plain query on a live device.
                    let on = unsafe { host.device.GetResourceAllocationInfo(0, &[small_desc]) };
                    if on.SizeInBytes == u64::MAX || on.Alignment != SMALL_ALIGN {
                        return None;
                    }
                    if !m.casts.is_empty() {
                        let c = castable_info(host, &small_desc, &m.casts)?;
                        if c.1 != SMALL_ALIGN {
                            return None;
                        }
                        return Some((on.SizeInBytes.max(c.0), SMALL_ALIGN));
                    }
                    Some((on.SizeInBytes, on.Alignment))
                },
            );
            one_desc.Alignment = desc_align;
            if saved > 0 {
                small_aligned_count += 1;
                small_saved_bytes = small_saved_bytes.saturating_add(saved);
            }
            (size, alignment)
        };
        ones.push(One {
            address,
            desc: one_desc,
            initial_layout: m.initial_layout,
            size,
            alignment,
            heap: if one_heap { 0 } else { kind(&m.desc) },
        });
        phys_hints.push(min_hint);
    }
    let excluded_persistent = excluded_info.len();
    let excluded_bytes: u64 = excluded_info.iter().map(|e| e.3).sum();
    // Whether this placement shares at all, decided once for it before any
    // host copy of it is made (`crate::cardmem::share_pool_of`): by the card
    // as before, or, with `XIAOHU_ALIAS_SHARE_BY_NEED=1`, by what its
    // members come to. The budget is read once, so the line states the
    // figure the decision was made on.
    let own_each: u64 = ones.iter().map(|o| o.size).sum::<u64>().saturating_add(excluded_bytes);
    let budget = crate::cardmem::figures().map(|f| f.budget);
    let Some(why) = crate::cardmem::share_pool_of(own_each, budget) else {
        tracing::info!(
            "alias pool: {} members, {} MiB with separate allocations ({}% of the card's budget of {} MiB): not \
             shared, neither card budget nor live commit headroom triggered sharing",
            ones.len() + excluded_persistent,
            own_each >> 20,
            (u128::from(own_each) * 100).checked_div(u128::from(budget.unwrap_or(0))).unwrap_or(0),
            budget.unwrap_or(0) >> 20,
        );
        return Err(Why::Room);
    };
    for &(address, desc, initial_layout, size, reason) in &excluded_info {
        tracing::info!(
            address = format_args!("{:#x}", address),
            width = desc.Width,
            height = desc.Height,
            depth_or_array = desc.DepthOrArraySize,
            mips = desc.MipLevels,
            format = desc.Format.0,
            flags = format_args!("{:#x}", desc.Flags.0),
            initial_layout,
            size_kb = size >> 10,
            placement = "committed on first use",
            reason,
            "alias pool: excluded persistent texture from heap sharing"
        );
    }
    // Sharing that only a placement's need turned on never overlaps members
    // in part: the strict all-pages rule, whatever its own switch says (unless
    // the player explicitly opted into `XIAOHU_ALIAS_SHARE_NARROW`).
    let strict = crate::perf_flags::alias_share_strict() || crate::cardmem::shares_by_need_only();
    let narrow = crate::perf_flags::alias_share_narrow();
    let policy = SharePolicy::decide(strict, narrow);
    let descs: Vec<D3D12_RESOURCE_DESC> = ones.iter().map(|o| o.desc).collect();
    let initial_layouts: Vec<u32> = ones.iter().map(|o| o.initial_layout).collect();
    let excluded: Vec<Option<&'static str>> = vec![None; ones.len()];
    let mut common_writable: Vec<String> = Vec::new();
    let mut common_writable_total = 0usize;
    for o in &ones {
        if o.desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER
            && o.initial_layout == crate::barriers::LAYOUT_COMMON
        {
            common_writable_total += 1;
            if common_writable.len() < 8 {
                common_writable.push(format!(
                    "{:#x} {}x{} f{} mips {} flags {:#x} ({} KB)",
                    o.address,
                    o.desc.Width,
                    o.desc.Height,
                    o.desc.Format.0,
                    o.desc.MipLevels,
                    o.desc.Flags.0,
                    o.size >> 10,
                ));
            }
        }
    }
    if common_writable_total > 0 {
        tracing::info!(
            count = common_writable_total,
            sample = %common_writable.join("; "),
            "alias pool: writable textures created with LAYOUT_COMMON initial layout"
        );
    }
    let hdr_isolate = crate::perf_flags::alias_hdr_isolate();
    let ShareAnalysis { shares, own_pages, common, mut partial, narrow_stats } =
        compute_share_matrix_with_layouts_hdr(&descs, &initial_layouts, &by_page, policy, hdr_isolate);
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
                if shares.get(i, j) { "overlapping" } else { "disjoint" },
                describe(i),
                describe(j)
            );
        }
        tracing::debug!(
            "alias pool: {} partial pairs out of {} sharing pairs; policy={} strict={} narrow={}",
            partial.len(),
            common.len(),
            policy.as_str(),
            strict,
            narrow
        );
    }
    // Largest first, each at the lowest offset (0, or the end of one
    // placed) where everything placed that it would overlap satisfies `policy`.
    let heaps_n = if one_heap { 1 } else { 3 };
    let slots: Vec<PackItem> = ones
        .iter()
        .map(|o| PackItem { address: o.address, size: o.size, alignment: o.alignment, heap: o.heap })
        .collect();
    let is_texture: Vec<bool> = ones
        .iter()
        .map(|o| o.desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER)
        .collect();
    let (offsets, placed, multi_pack) = if crate::perf_flags::pool_pack() {
        let pack = pack_members_multi(&slots, &shares, &phys_hints, heaps_n);
        let summary = MultiPackSummary {
            baseline_bytes: pack.baseline_bytes,
            best_bytes: pack.best_bytes,
            winners: pack.winners,
            strategies_tried: pack.strategies_tried,
            strategy_bytes: pack.strategy_bytes,
            elapsed_us: pack.elapsed_us,
        };
        (pack.offsets, pack.placed, Some(summary))
    } else {
        let (offsets, placed) = pack_members(&slots, &shares, heaps_n);
        (offsets, placed, None)
    };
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
        let (narrow_s, _) =
            build_shares_for_policy(&descs, &excluded, &own_pages, &common, SharePolicy::Narrow);
        summary.push(format!("narrow: {} MB", total_top(&pack_members(&slots, &narrow_s, heaps_n).1) >> 20));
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
        let alignment = there
            .iter()
            .map(|p| ones[p.2].alignment)
            .max()
            .unwrap_or(PAGE as u64)
            .max(PAGE as u64);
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
    if narrow {
        tracing::info!(
            "alias pool: {:#x}+{:#x} (pool #{id}) laid out on the host: {} members of {} with pages under them, {} MB with \
             memory of its own each, {} MB in {} heap(s), policy=narrow (strict=false, narrow=true; {}/{} pool textures sharing \
             heap memory; {} protected members, {} partial pairs disjoint, {} partial pairs shared, {} shoreline pairs isolated), \
             shared {why}",
            range.0,
            range.1 - range.0,
            ones.len(),
            members.range(range.0..range.1).count(),
            own >> 20,
            held >> 20,
            heaps.len(),
            tex_sharing,
            tex_total,
            narrow_stats.protected_hdr_float + narrow_stats.protected_packed_uav,
            narrow_stats.blocked_partial_pairs,
            narrow_stats.shared_partial_pairs,
            narrow_stats.shoreline_isolated_pairs,
        );
    } else {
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
    }
    static LOGGED_SHARE_ONCE: std::sync::Once = std::sync::Once::new();
    LOGGED_SHARE_ONCE.call_once(|| {
        if narrow {
            tracing::info!(
                policy = policy.as_str(),
                strict = false,
                narrow = true,
                textures = tex_total,
                sharing_textures = tex_sharing,
                disjoint_textures = tex_total.saturating_sub(tex_sharing),
                sharing_pairs = common.len(),
                partial_pairs = partial.len(),
                protected_hdr_float = narrow_stats.protected_hdr_float,
                protected_packed_uav = narrow_stats.protected_packed_uav,
                blocked_partial_pairs = narrow_stats.blocked_partial_pairs,
                shared_partial_pairs = narrow_stats.shared_partial_pairs,
                shoreline_isolated_pairs = narrow_stats.shoreline_isolated_pairs,
                excluded_persistent,
                excluded_persistent_kb = excluded_bytes >> 10,
                own_mb = own >> 20,
                heap_mb = held >> 20,
                heaps = heaps.len(),
                "alias pool: texture sharing summary (XIAOHU_ALIAS_SHARE_NARROW)"
            );
        } else {
            tracing::info!(
                strict,
                textures = tex_total,
                sharing_textures = tex_sharing,
                disjoint_textures = tex_total.saturating_sub(tex_sharing),
                sharing_pairs = common.len(),
                partial_pairs = partial.len(),
                shoreline_isolated_pairs = narrow_stats.shoreline_isolated_pairs,
                excluded_persistent,
                excluded_persistent_kb = excluded_bytes >> 10,
                own_mb = own >> 20,
                heap_mb = held >> 20,
                heaps = heaps.len(),
                "alias pool: texture sharing summary (XIAOHU_ALIAS_SHARE_STRICT)"
            );
        }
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
    if let Some(pack) = &multi_pack {
        let saved_bytes = pack.baseline_bytes.saturating_sub(pack.best_bytes);
        tracing::info!(
            pool_id = id,
            baseline_mb = pack.baseline_bytes >> 20,
            packed_mb = pack.best_bytes >> 20,
            saved_mb = saved_bytes >> 20,
            saved_kb = saved_bytes >> 10,
            strategy = %pack.winners.join("+"),
            strategies = pack.strategies_tried,
            elapsed_us = pack.elapsed_us,
            "alias pool: multi-strategy bin packing summary (XIAOHU_POOL_PACK)"
        );
        if tracing::enabled!(tracing::Level::DEBUG) {
            let per_strategy: Vec<String> = pack
                .strategy_bytes
                .iter()
                .map(|(name, bytes)| format!("{name}: {} MB", bytes >> 20))
                .collect();
            tracing::debug!(
                pool_id = id,
                "alias pool: XIAOHU_POOL_PACK strategy totals: {}",
                per_strategy.join(", ")
            );
        }
    }
    if small_align_on {
        tracing::info!(
            pool_id = id,
            textures = small_aligned_count,
            saved_bytes = small_saved_bytes,
            saved_kb = small_saved_bytes >> 10,
            "alias pool: 4 KiB small-texture placement summary (XIAOHU_SMALL_TEX_ALIGN)"
        );
    }
    if hdr_isolate {
        tracing::info!(
            pool_id = id,
            hdr_isolated_pairs = narrow_stats.hdr_isolated_pairs,
            hdr_preserved_pairs = narrow_stats.hdr_preserved_pairs,
            shoreline_isolated_pairs = narrow_stats.shoreline_isolated_pairs,
            heap_mb = held >> 20,
            "alias pool: non-cascading HDR alias isolation summary (XIAOHU_ALIAS_HDR_ISOLATE)"
        );
    }
    Ok(Layout { id, range, placement, heaps, places, excluded: excluded_addrs })
}

/// Alias-pool host-heap overlap policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SharePolicy {
    /// Any shared 64 KiB physical page allows overlap (`XIAOHU_ALIAS_SHARE_STRICT=0` and narrow off).
    AnyPage,
    /// All physical pages of the smaller member must be shared (`XIAOHU_ALIAS_SHARE_STRICT=1` or by-need).
    StrictAll,
    /// Opt-in narrow rule (`XIAOHU_ALIAS_SHARE_NARROW=1`): strict all-pages-of-smaller-member
    /// protection on pairs touching HDR colour, reflection, volumetric, or packed `R9G9B9E5`
    /// (`R32_UINT` UAV) textures, plus mutual-full-page isolation for the shoreline `RGBA32F` UAV /
    /// `R11G11B10_FLOAT` RT+UAV pair; any-shared-page overlap for transient buffers, depth/shadow
    /// maps, G-buffer, and mask textures.
    Narrow,
}

impl SharePolicy {
    const fn decide(strict: bool, narrow: bool) -> Self {
        if narrow {
            Self::Narrow
        } else if strict {
            Self::StrictAll
        } else {
            Self::AnyPage
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::AnyPage => "any",
            Self::StrictAll => "strict",
            Self::Narrow => "narrow",
        }
    }
}

/// Classification of an alias-pool member under [`SharePolicy::Narrow`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NarrowClass {
    /// Transient / non-HDR resource (buffer, depth/stencil, shadow map, G-buffer UNORM/SNORM,
    /// motion/mask/AO): safe to overlap on any shared console page with another `Transient` member.
    Transient,
    /// Floating-point HDR colour, reflection, volumetric, or probe texture (`R11G11B10_FLOAT`,
    /// `R16G16B16A16_FLOAT`/`TYPELESS`, `R32G32B32A32_FLOAT`/`TYPELESS`, `R9G9B9E5_SHAREDEXP`):
    /// must not partially overlap any other alias-pool member.
    HdrFloatTexture,
    /// Single-sample non-depth `R32_UINT` UAV texture carrying packed `R9G9B9E5` HDR radiance
    /// (opaque/glass/water reflection temporal resolve, sky/light probes, bounced diffuse lighting;
    /// see `crate::formatviews` `CASTS = [(42, 67)]`).
    PackedRadianceUav,
}

fn narrow_protection_class(desc: &D3D12_RESOURCE_DESC) -> NarrowClass {
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R16G16B16A16_TYPELESS, DXGI_FORMAT_R32G32B32A32_FLOAT,
        DXGI_FORMAT_R32G32B32A32_TYPELESS, DXGI_FORMAT_R32_UINT,
        DXGI_FORMAT_R9G9B9E5_SHAREDEXP,
    };
    if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        return NarrowClass::Transient;
    }
    if (desc.Flags & D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL).0 != 0 {
        return NarrowClass::Transient;
    }
    match desc.Format {
        DXGI_FORMAT_R11G11B10_FLOAT
        | DXGI_FORMAT_R16G16B16A16_FLOAT
        | DXGI_FORMAT_R16G16B16A16_TYPELESS
        | DXGI_FORMAT_R32G32B32A32_FLOAT
        | DXGI_FORMAT_R32G32B32A32_TYPELESS
        | DXGI_FORMAT_R9G9B9E5_SHAREDEXP => NarrowClass::HdrFloatTexture,
        DXGI_FORMAT_R32_UINT
            if (desc.Flags & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS).0 != 0
                && desc.SampleDesc.Count <= 1 =>
        {
            NarrowClass::PackedRadianceUav
        }
        _ => NarrowClass::Transient,
    }
}

/// Returns whether `(a, b)` is the shoreline float-texture pair: a 2D `R32G32B32A32_FLOAT`
/// UAV-only storage texture aliased against a 2D `R11G11B10_FLOAT` RT+UAV render target.
/// When one member is a strict subset of the other's pages (`common < max(pages_a, pages_b)`),
/// opaque host swizzle layouts corrupt shoreline edges even when `common == min(pages_a, pages_b)`.
fn is_shoreline_float_pair(a: &D3D12_RESOURCE_DESC, b: &D3D12_RESOURCE_DESC) -> bool {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R32G32B32A32_FLOAT,
    };
    let (storage, target) = match (a.Format, b.Format) {
        (DXGI_FORMAT_R32G32B32A32_FLOAT, DXGI_FORMAT_R11G11B10_FLOAT) => (a, b),
        (DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R32G32B32A32_FLOAT) => (b, a),
        _ => return false,
    };
    storage.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && target.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && (storage.Flags == D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
            || storage.Flags
                == (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET
                    | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS))
        && target.Flags == (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
}

/// Returns whether `desc` is a 2D HDR floating-point RT/UAV texture eligible
/// for cross-format HDR alias conflict isolation (`XIAOHU_ALIAS_HDR_ISOLATE`).
fn is_hdr_float_rw_2d(desc: &D3D12_RESOURCE_DESC) -> bool {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R16G16B16A16_TYPELESS, DXGI_FORMAT_R32G32B32A32_FLOAT,
        DXGI_FORMAT_R32G32B32A32_TYPELESS, DXGI_FORMAT_R9G9B9E5_SHAREDEXP,
    };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D {
        return false;
    }
    let rw = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0 | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0;
    if desc.Flags.0 & rw == 0 {
        return false;
    }
    matches!(
        desc.Format,
        DXGI_FORMAT_R11G11B10_FLOAT
            | DXGI_FORMAT_R16G16B16A16_FLOAT
            | DXGI_FORMAT_R16G16B16A16_TYPELESS
            | DXGI_FORMAT_R32G32B32A32_FLOAT
            | DXGI_FORMAT_R32G32B32A32_TYPELESS
            | DXGI_FORMAT_R9G9B9E5_SHAREDEXP
    )
}

/// Returns whether `(a, b)` is an incompatible cross-format 2D HDR floating-point
/// RT/UAV pair with mismatched sizes or partial guest-page overlap.
/// Same-format pairs remain eligible to share when their footprints align.
fn is_incompatible_hdr_float_pair(
    a: &D3D12_RESOURCE_DESC,
    b: &D3D12_RESOURCE_DESC,
    pages_a: u32,
    pages_b: u32,
    common_pages: u32,
) -> bool {
    a.Format != b.Format
        && is_hdr_float_rw_2d(a)
        && is_hdr_float_rw_2d(b)
        && (pages_a != pages_b || common_pages < pages_a)
}

/// Non-cascading conflict resolver for page-backed tiled alias sets: orders
/// conflicting pairs descending by the smaller member's size so detaching an
/// intermediate member against a larger partner skips already-detached members
/// instead of cascading onto compatible smaller textures, and keeps `shares`
/// symmetric and consistent with `pages_of`.
#[cfg(test)]
fn isolate_tiled_hdr_conflicts(
    sizes: &[u64],
    conflicts: &mut [(usize, usize)],
    pages_of: &mut [Vec<[usize; 2]>],
    shares: &mut ShareBits,
) -> usize {
    conflicts.sort_by_key(|&(i, j)| (std::cmp::Reverse(sizes[i].min(sizes[j])), i, j));
    let mut isolated = 0usize;
    let count = pages_of.len();
    for &(i, j) in conflicts.iter() {
        if pages_of[i].is_empty() || pages_of[j].is_empty() {
            shares.clear_pair(i, j);
            continue;
        }
        let smaller = if sizes[i] <= sizes[j] { i } else { j };
        pages_of[smaller].clear();
        for k in 0..count {
            shares.clear_pair(smaller, k);
        }
        isolated += 1;
    }
    isolated
}

/// Whether `desc` is a large square full-mip-chain colour compositing texture
/// (e.g. pool #1's ten `2048x2048 mips=12` `RT|UAV` material-compositing
/// textures, `21.4 MiB` each). Runtime live-overlap tracking proved that these
/// textures are transitioned into `LAYOUT_COMMON` during asset load and stay
/// live across thousands of frames without returning to `LAYOUT_UNDEFINED`;
/// aliasing them with transient per-frame targets corrupts baked building
/// albedo/tint surfaces (intermittent purple motel walls).
fn is_persistent_compositing_texture(desc: &D3D12_RESOURCE_DESC) -> bool {
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_TEXTURE2D;
    desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.SampleDesc.Count <= 1
        && desc.Width >= 1024
        && desc.Height >= 1024
        && desc.Width == u64::from(desc.Height)
        && desc.MipLevels >= 11
        && desc.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0 == 0
        && desc.Flags.0
            & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0 | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0)
            != 0
}

/// Returns the reason a pool member's contents must persist across frames and
/// therefore must never share heap memory with any other pool member, or `None`
/// if it is a normal transient alias-pool member.
///
/// Excluded cases (textures only; buffers always start in `LAYOUT_UNDEFINED`
/// on `CreatePlacedResource2`):
/// 1. Read-only / non-target / non-UAV textures (`Flags` has none of
///    `ALLOW_RENDER_TARGET | ALLOW_DEPTH_STENCIL | ALLOW_UNORDERED_ACCESS`):
///    cannot be transient render or compute targets; typically copy-uploaded
///    once (palettes, LUTs, decal/material atlases) and read across frames.
/// 2. Textures created in an explicit defined initial layout (neither
///    `LAYOUT_UNDEFINED` nor `LAYOUT_COMMON`): live from creation rather than
///    discarded out of `LAYOUT_UNDEFINED` on each pass.
/// 3. Large square full-mip-chain colour compositing textures
///    ([`is_persistent_compositing_texture`]), which stay live in
///    `LAYOUT_COMMON` across frames after load.
fn persistent_exclusion_reason(desc: &D3D12_RESOURCE_DESC, initial_layout: u32) -> Option<&'static str> {
    if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        return None;
    }
    const TRANSIENT_WRITABLE: i32 = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0
        | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0
        | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0;
    if desc.Flags.0 & TRANSIENT_WRITABLE == 0 {
        return Some("read-only texture (no RT/DS/UAV flags)");
    }
    if initial_layout != crate::barriers::LAYOUT_UNDEFINED
        && initial_layout != crate::barriers::LAYOUT_COMMON
    {
        return Some("defined initial layout (not UNDEFINED/COMMON)");
    }
    if is_persistent_compositing_texture(desc) {
        return Some("full-mip compositing texture (persists across frames in LAYOUT_COMMON)");
    }
    None
}

/// Returns whether two alias-pool members sharing `common_pages` console physical pages
/// may overlap in a host heap under `policy`.
fn pair_may_overlap(
    policy: SharePolicy,
    desc_i: &D3D12_RESOURCE_DESC,
    desc_j: &D3D12_RESOURCE_DESC,
    pages_i: u32,
    pages_j: u32,
    common_pages: u32,
) -> bool {
    if common_pages == 0 {
        return false;
    }
    let small = pages_i.min(pages_j).max(1);
    let large = pages_i.max(pages_j).max(1);
    match policy {
        SharePolicy::AnyPage => true,
        SharePolicy::StrictAll => {
            if is_shoreline_float_pair(desc_i, desc_j) && common_pages < large {
                return false;
            }
            common_pages >= small
        }
        SharePolicy::Narrow => {
            if is_shoreline_float_pair(desc_i, desc_j) && common_pages < large {
                return false;
            }
            let protected = narrow_protection_class(desc_i) != NarrowClass::Transient
                || narrow_protection_class(desc_j) != NarrowClass::Transient;
            if protected {
                common_pages >= small
            } else {
                true
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct NarrowStats {
    protected_hdr_float: usize,
    protected_packed_uav: usize,
    blocked_partial_pairs: usize,
    shared_partial_pairs: usize,
    shoreline_isolated_pairs: usize,
    hdr_isolated_pairs: usize,
    hdr_preserved_pairs: usize,
}

struct ShareAnalysis {
    shares: ShareBits,
    own_pages: Vec<u32>,
    common: HashMap<(usize, usize), u32>,
    partial: Vec<(f64, usize, usize, u32)>,
    narrow_stats: NarrowStats,
}

fn collect_page_overlaps(
    count: usize,
    by_page: &HashMap<[usize; 2], Vec<usize>>,
) -> (Vec<u32>, HashMap<(usize, usize), u32>, Vec<(f64, usize, usize, u32)>) {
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
    let mut partial = Vec::new();
    for (&(i, j), &n) in &common {
        let small = own_pages[i].min(own_pages[j]).max(1);
        let part = f64::from(n) / f64::from(small);
        if part < 1.0 {
            partial.push((part, i, j, n));
        }
    }
    (own_pages, common, partial)
}

/// Computes which pairs of alias-pool members may overlap in a host heap under
/// `policy`, excluding any persistent member (`persistent_exclusion_reason`).
#[cfg(test)]
fn compute_share_matrix_with_layouts(
    descs: &[D3D12_RESOURCE_DESC],
    initial_layouts: &[u32],
    by_page: &HashMap<[usize; 2], Vec<usize>>,
    policy: SharePolicy,
) -> ShareAnalysis {
    compute_share_matrix_with_layouts_hdr(descs, initial_layouts, by_page, policy, false)
}

fn compute_share_matrix_with_layouts_hdr(
    descs: &[D3D12_RESOURCE_DESC],
    initial_layouts: &[u32],
    by_page: &HashMap<[usize; 2], Vec<usize>>,
    policy: SharePolicy,
    hdr_isolate: bool,
) -> ShareAnalysis {
    let excluded: Vec<Option<&'static str>> = descs
        .iter()
        .zip(initial_layouts.iter().copied())
        .map(|(d, l)| persistent_exclusion_reason(d, l))
        .collect();
    let (own_pages, common, partial) = collect_page_overlaps(descs.len(), by_page);
    let (shares, narrow_stats) =
        build_shares_for_policy_with(descs, &excluded, &own_pages, &common, policy, hdr_isolate);
    ShareAnalysis { shares, own_pages, common, partial, narrow_stats }
}

/// Computes which pairs of alias-pool members may overlap in a host heap under
/// `policy` assuming `LAYOUT_UNDEFINED` initial layout for every member.
#[cfg(test)]
fn compute_share_matrix_for_policy(
    descs: &[D3D12_RESOURCE_DESC],
    by_page: &HashMap<[usize; 2], Vec<usize>>,
    policy: SharePolicy,
) -> ShareAnalysis {
    let layouts = vec![crate::barriers::LAYOUT_UNDEFINED; descs.len()];
    compute_share_matrix_with_layouts(descs, &layouts, by_page, policy)
}

fn build_shares_for_policy(
    descs: &[D3D12_RESOURCE_DESC],
    excluded: &[Option<&'static str>],
    own_pages: &[u32],
    common: &HashMap<(usize, usize), u32>,
    policy: SharePolicy,
) -> (ShareBits, NarrowStats) {
    build_shares_for_policy_with(descs, excluded, own_pages, common, policy, false)
}

fn build_shares_for_policy_with(
    descs: &[D3D12_RESOURCE_DESC],
    excluded: &[Option<&'static str>],
    own_pages: &[u32],
    common: &HashMap<(usize, usize), u32>,
    policy: SharePolicy,
    hdr_isolate: bool,
) -> (ShareBits, NarrowStats) {
    let count = descs.len();
    let mut shares = ShareBits::new(count);
    let mut stats = NarrowStats::default();
    if policy == SharePolicy::Narrow {
        for desc in descs {
            match narrow_protection_class(desc) {
                NarrowClass::HdrFloatTexture => stats.protected_hdr_float += 1,
                NarrowClass::PackedRadianceUav => stats.protected_packed_uav += 1,
                NarrowClass::Transient => {}
            }
        }
    }
    for (&(i, j), &n) in common {
        if excluded[i].is_some() || excluded[j].is_some() {
            continue;
        }
        let small = own_pages[i].min(own_pages[j]).max(1);
        let large = own_pages[i].max(own_pages[j]).max(1);
        let is_partial = n < small;
        let allowed = pair_may_overlap(policy, &descs[i], &descs[j], own_pages[i], own_pages[j], n);
        if allowed {
            if hdr_isolate
                && is_incompatible_hdr_float_pair(&descs[i], &descs[j], own_pages[i], own_pages[j], n)
            {
                // Pairwise isolation in the placed-heap matrix: clears only
                // this conflicting cross-format pair without cascading onto
                // compatible neighbors of either member.
                stats.hdr_isolated_pairs += 1;
            } else {
                shares.set_pair(i, j);
                if hdr_isolate && is_hdr_float_rw_2d(&descs[i]) && is_hdr_float_rw_2d(&descs[j]) {
                    stats.hdr_preserved_pairs += 1;
                }
                if is_partial {
                    stats.shared_partial_pairs += 1;
                }
            }
        } else if is_partial {
            stats.blocked_partial_pairs += 1;
        } else if matches!(policy, SharePolicy::StrictAll | SharePolicy::Narrow)
            && is_shoreline_float_pair(&descs[i], &descs[j])
            && n < large
        {
            stats.shoreline_isolated_pairs += 1;
        }
    }
    (shares, stats)
}

/// Computes which pairs of alias-pool members may overlap in a host heap by a uniform
/// shared-page fraction `min` (`0.0` = any shared page, `1.0` = all of the smaller member's pages).
#[cfg(test)]
fn compute_share_matrix(
    count: usize,
    by_page: &HashMap<[usize; 2], Vec<usize>>,
    min: f64,
) -> ShareAnalysis {
    let (own_pages, common, partial) = collect_page_overlaps(count, by_page);
    let shares = build_shares_from_common(count, &own_pages, &common, min);
    ShareAnalysis { shares, own_pages, common, partial, narrow_stats: NarrowStats::default() }
}

fn build_shares_from_common(
    count: usize,
    own_pages: &[u32],
    common: &HashMap<(usize, usize), u32>,
    min: f64,
) -> ShareBits {
    let mut shares = ShareBits::new(count);
    for (&(i, j), &n) in common {
        let small = own_pages[i].min(own_pages[j]).max(1);
        let part = f64::from(n) / f64::from(small);
        if part >= min {
            shares.set_pair(i, j);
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
    shares: &ShareBits,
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
        let share_row = shares.row(i);
        let at = ends[item.heap]
            .iter()
            .map(|&end| end.next_multiple_of(item.alignment))
            .find(|&at| {
                there.iter().all(|&(from, to, j)| {
                    to <= at || from >= at + item.size || ShareBits::row_has(share_row, j)
                })
            })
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

/// Summary logged once per layout when `XIAOHU_POOL_PACK` is enabled.
struct MultiPackSummary {
    baseline_bytes: u64,
    best_bytes: u64,
    winners: Vec<&'static str>,
    strategies_tried: usize,
    strategy_bytes: Vec<(&'static str, u64)>,
    elapsed_us: u64,
}

/// Full output of [`pack_members_multi`].
struct MultiPackResult {
    offsets: Vec<u64>,
    placed: Vec<Vec<(u64, u64, usize)>>,
    baseline_bytes: u64,
    best_bytes: u64,
    winners: Vec<&'static str>,
    strategies_tried: usize,
    strategy_bytes: Vec<(&'static str, u64)>,
    elapsed_us: u64,
}

const PACK_STRATEGY_NAMES: [&str; 9] = [
    "largest-first",
    "phys-page-hint",
    "alignment-first",
    "fewest-shares",
    "most-shares",
    "address-order",
    "constrained-affinity",
    "largest-max-overlap",
    "dsatur-affinity",
];

/// Exact D3D12 heap size (`D3D12_HEAP_DESC::SizeInBytes`) that `lay_out` will
/// request for one heap given its placed intervals `(from, to, item_idx)`.
fn rounded_heap_size(items: &[PackItem], there: &[(u64, u64, usize)]) -> u64 {
    let top = there
        .iter()
        .map(|p| p.1)
        .max()
        .unwrap_or(0)
        .max(PAGE as u64)
        .next_multiple_of(PAGE as u64);
    let alignment = there
        .iter()
        .map(|p| items[p.2].alignment)
        .max()
        .unwrap_or(PAGE as u64)
        .max(PAGE as u64);
    top.next_multiple_of(alignment)
}

/// Places one heap's `order` of item indices using exact lowest-offset
/// first-fit under `shares`.
///
/// Maintains `placed` sorted by `from` ascending so each item's exact minimum
/// aligned offset with no forbidden overlap is found in one O(k) scan.
fn pack_heap_first_fit(
    items: &[PackItem],
    shares: &ShareBits,
    order: &[usize],
) -> Vec<(u64, u64, usize)> {
    let mut placed: Vec<(u64, u64, usize)> = Vec::with_capacity(order.len());
    for &i in order {
        let size = items[i].size;
        let align = items[i].alignment.max(1);
        let share_row = shares.row(i);
        let mut at = 0u64;
        for &(from, to, j) in &placed {
            if from >= at.saturating_add(size) {
                break;
            }
            if to <= at || (ShareBits::row_has(share_row, j) && shares.get(j, i)) {
                continue;
            }
            at = to.next_multiple_of(align);
        }
        let end = at.saturating_add(size);
        let pos = placed.partition_point(|&(from, _, _)| from <= at);
        placed.insert(pos, (at, end, i));
    }
    placed
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AffinityMode {
    /// Among offsets that fit within the current heap top, first minimize
    /// unplaced peers blocked on overlapped partners, then maximize overlap.
    PreservePeers,
    /// Among offsets that fit within the current heap top, first maximize
    /// compatible overlap (saving empty holes for isolated items), then
    /// minimize unplaced peers blocked.
    MaxOverlap,
}

/// Incremental compatibility-preserving best-fit placer for one heap under the
/// exact pairwise `share_bits` safety matrix.
struct AffinityPlacer<'a> {
    items: &'a [PackItem],
    heap_items: &'a [usize],
    share_bits: &'a [u64],
    words: usize,
    placed: Vec<(u64, u64, usize)>,
    unplaced_bits: Vec<u64>,
    gaps: Vec<(u64, u64)>,
    cands: Vec<u64>,
    lost_mask: Vec<u64>,
    current_top: u64,
}

impl<'a> AffinityPlacer<'a> {
    const MAX_EXTRA_CANDS: usize = 12;

    fn new(items: &'a [PackItem], heap_items: &'a [usize], share_bits: &'a [u64], words: usize) -> Self {
        let m = heap_items.len();
        let mut unplaced_bits = vec![0u64; words];
        for li in 0..m {
            unplaced_bits[li >> 6] |= 1u64 << (li & 63);
        }
        Self {
            items,
            heap_items,
            share_bits,
            words,
            placed: Vec::with_capacity(m),
            unplaced_bits,
            gaps: Vec::new(),
            cands: Vec::with_capacity(Self::MAX_EXTRA_CANDS + 2),
            lost_mask: vec![0u64; words],
            current_top: 0,
        }
    }

    fn place_one(&mut self, li: usize, mode: AffinityMode) {
        self.unplaced_bits[li >> 6] &= !(1u64 << (li & 63));
        let gi = self.heap_items[li];
        let size = self.items[gi].size;
        let align = self.items[gi].alignment.max(1);
        if size == 0 {
            let pos = self.placed.partition_point(|&(from, _, _)| from == 0);
            self.placed.insert(pos, (0, 0, li));
            return;
        }
        let words = self.words;
        let row_off = li * words;
        let share_bits = self.share_bits;
        let is_compat = |lj: usize| -> bool {
            (share_bits[row_off + (lj >> 6)] & (1u64 << (lj & 63))) != 0
        };

        // Sweep `placed` (sorted by `from`) once to collect all maximal
        // conflict-free gaps `[cand, gap_hi)` where `cand % align == 0`.
        self.gaps.clear();
        let mut gap_lo = 0u64;
        for &(from, to, lj) in &self.placed {
            if is_compat(lj) {
                continue;
            }
            if from > gap_lo {
                let cand = gap_lo.next_multiple_of(align);
                if cand.saturating_add(size) <= from {
                    self.gaps.push((cand, from));
                }
            }
            if to > gap_lo {
                gap_lo = to;
            }
        }
        let tail_cand = gap_lo.next_multiple_of(align);
        self.gaps.push((tail_cand, u64::MAX));

        // Score candidate offsets across feasible gaps. Gaps are strictly
        // ordered by `cand`, so as soon as `cand + size > current_top`, no
        // subsequent gap can fit inside `current_top` or yield a smaller top.
        let mut best_at = tail_cand;
        let mut best_inside_score: Option<(u64, u64, u64, u64)> = None;

        for &(cand, gap_hi) in &self.gaps {
            let cand_end = cand.saturating_add(size);
            if cand_end > self.current_top {
                if best_inside_score.is_none() {
                    best_at = cand;
                }
                break;
            }

            let hi_bound = gap_hi.min(self.current_top);
            let max_at = hi_bound.saturating_sub(size);
            self.cands.clear();
            self.cands.push(cand);
            let right = (max_at / align) * align;
            if right > cand {
                self.cands.push(right);
            }
            // Also try aligned starts of placed compatible items inside the
            // gap so `li` can snap directly onto an exact-clique partner.
            let mut extra = 0usize;
            let mut last_from_a = cand;
            let start_idx = self.placed.partition_point(|&(from, _, _)| from <= cand);
            for &(from, _, _) in &self.placed[start_idx..] {
                if from > max_at || extra >= Self::MAX_EXTRA_CANDS {
                    break;
                }
                let from_a = from.next_multiple_of(align);
                if from_a > last_from_a && from_a <= max_at && from_a != right {
                    self.cands.push(from_a);
                    last_from_a = from_a;
                    extra += 1;
                }
            }

            for &at in &self.cands {
                let end = at.saturating_add(size);
                self.lost_mask.fill(0);
                let mut ov_start = at;
                let mut overlap_bytes = 0u64;
                for &(from, to, lj) in &self.placed {
                    if from >= end {
                        break;
                    }
                    if to <= at {
                        continue;
                    }
                    let seg_lo = from.max(ov_start);
                    let seg_hi = to.min(end);
                    if seg_hi > seg_lo {
                        overlap_bytes += seg_hi - seg_lo;
                        ov_start = seg_hi;
                    }
                    let j_off = lj * words;
                    for w in 0..words {
                        self.lost_mask[w] |= (share_bits[j_off + w] & self.unplaced_bits[w]) & !share_bits[row_off + w];
                    }
                }
                let lost_peers: u64 = self.lost_mask.iter().map(|w| u64::from(w.count_ones())).sum();
                let slack = if gap_hi < u64::MAX {
                    gap_hi.saturating_sub(end)
                } else {
                    self.current_top.saturating_sub(end)
                };
                // Lower tuple is better.
                let score = match mode {
                    AffinityMode::PreservePeers => (lost_peers, u64::MAX - overlap_bytes, slack, at),
                    AffinityMode::MaxOverlap => (u64::MAX - overlap_bytes, lost_peers, slack, at),
                };
                if best_inside_score.is_none_or(|prev| score < prev) {
                    best_inside_score = Some(score);
                    best_at = at;
                }
            }
        }

        let end = best_at.saturating_add(size);
        if end > self.current_top {
            self.current_top = end;
        }
        let pos = self.placed.partition_point(|&(from, _, _)| from <= best_at);
        self.placed.insert(pos, (best_at, end, li));
    }

    fn finish(self) -> Vec<(u64, u64, usize)> {
        self.placed
            .into_iter()
            .map(|(from, to, li)| (from, to, self.heap_items[li]))
            .collect()
    }
}

/// Places one heap's items in `local_order` (indices into `heap_items`) using
/// compatibility-preserving best-fit placement under the exact same pairwise
/// `share_bits` safety matrix.
fn pack_heap_affinity(
    items: &[PackItem],
    heap_items: &[usize],
    share_bits: &[u64],
    words: usize,
    local_order: &[usize],
    mode: AffinityMode,
) -> Vec<(u64, u64, usize)> {
    let mut placer = AffinityPlacer::new(items, heap_items, share_bits, words);
    for &li in local_order {
        placer.place_one(li, mode);
    }
    placer.finish()
}

/// Dynamic weighted conflict-saturation (DSATUR) packing for one heap: at each
/// step picks the unplaced item blocked by the most already-placed bytes
/// (growing peak-live conflict cliques cleanly first), then places it via
/// peer-preserving affinity under the exact same `share_bits` safety matrix.
fn pack_heap_dsatur_affinity(
    items: &[PackItem],
    heap_items: &[usize],
    share_bits: &[u64],
    share_count: &[usize],
    words: usize,
) -> Vec<(u64, u64, usize)> {
    let m = heap_items.len();
    let mut placer = AffinityPlacer::new(items, heap_items, share_bits, words);
    let mut blocked_bytes = vec![0u64; m];

    for _ in 0..m {
        let mut best_li = None;
        let mut best_key = (0u64, 0u64, 0usize, 0usize);
        for u in 0..m {
            if (placer.unplaced_bits[u >> 6] & (1u64 << (u & 63))) == 0 {
                continue;
            }
            let gu = heap_items[u];
            let key = (
                blocked_bytes[u],
                items[gu].size,
                usize::MAX - share_count[u],
                usize::MAX - items[gu].address,
            );
            if best_li.is_none() || key > best_key {
                best_li = Some(u);
                best_key = key;
            }
        }
        let Some(li) = best_li else {
            break;
        };
        placer.place_one(li, AffinityMode::PreservePeers);
        let row_off = li * words;
        let li_size = items[heap_items[li]].size;
        for u in 0..m {
            if (placer.unplaced_bits[u >> 6] & (1u64 << (u & 63))) != 0
                && (share_bits[row_off + (u >> 6)] & (1u64 << (u & 63))) == 0
            {
                blocked_bytes[u] = blocked_bytes[u].saturating_add(li_size);
            }
        }
    }
    placer.finish()
}

/// Multi-strategy deterministic alias-pool bin packer (`XIAOHU_POOL_PACK`).
///
/// Runs 9 deterministic packing strategies per heap under the **exact same**
/// pairwise overlap matrix `shares` (never introducing any new sharing between
/// targets that may not share) and selects the layout with the smallest
/// rounded D3D12 heap size. Strategy 0 (`largest-first`) is exact baseline
/// `pack_members`, so the chosen layout is guaranteed never to exceed the
/// baseline heap footprint.
fn pack_members_multi(
    items: &[PackItem],
    shares: &ShareBits,
    phys_hints: &[(u32, u64)],
    heaps_n: usize,
) -> MultiPackResult {
    let started = std::time::Instant::now();
    let mut offsets = vec![0u64; items.len()];
    let mut placed: Vec<Vec<(u64, u64, usize)>> = vec![Vec::new(); heaps_n];
    let mut winners: Vec<&'static str> = vec![PACK_STRATEGY_NAMES[0]; heaps_n];
    let mut strategy_totals = [0u64; PACK_STRATEGY_NAMES.len()];
    let mut baseline_bytes = 0u64;
    let mut best_bytes = 0u64;

    let hint_of = |i: usize| phys_hints.get(i).copied().unwrap_or((u32::MAX, i as u64));

    for heap_idx in 0..heaps_n {
        let heap_items: Vec<usize> = (0..items.len()).filter(|&i| items[i].heap == heap_idx).collect();
        let m = heap_items.len();
        if m == 0 {
            let empty_size = rounded_heap_size(items, &[]);
            baseline_bytes += empty_size;
            best_bytes += empty_size;
            for total in &mut strategy_totals {
                *total += empty_size;
            }
            continue;
        }

        // Precompute same-heap symmetric share bitset and degree/byte stats.
        let words = m.div_ceil(64).max(1);
        let mut share_bits = vec![0u64; m * words];
        let mut share_count = vec![0usize; m];
        let mut share_bytes = vec![0u64; m];
        for li in 0..m {
            let gi = heap_items[li];
            let share_row = shares.row(gi);
            for lj in 0..m {
                let gj = heap_items[lj];
                if li != lj && ShareBits::row_has(share_row, gj) && shares.get(gj, gi) {
                    share_bits[li * words + (lj >> 6)] |= 1u64 << (lj & 63);
                    share_count[li] += 1;
                    share_bytes[li] = share_bytes[li].saturating_add(items[gj].size);
                }
            }
        }

        // Build local index orderings 0..m for each strategy.
        let mut local: Vec<usize> = (0..m).collect();
        let mut best_placed: Option<Vec<(u64, u64, usize)>> = None;
        let mut best_heap_bytes = u64::MAX;
        let mut best_name = PACK_STRATEGY_NAMES[0];

        for strat in 0..PACK_STRATEGY_NAMES.len() {
            match strat {
                0 => {
                    // Baseline: largest first, address tie-break (exact legacy order).
                    local.sort_by_key(|&li| {
                        let gi = heap_items[li];
                        (std::cmp::Reverse(items[gi].size), items[gi].address)
                    });
                }
                1 => {
                    // Console physical-page hint order: keeps title's physical aliasing bands together.
                    local.sort_by_key(|&li| {
                        let gi = heap_items[li];
                        (hint_of(gi), std::cmp::Reverse(items[gi].size), items[gi].address)
                    });
                }
                2 => {
                    // Highest alignment first (packs 4 MiB MSAA targets cleanly without padding holes).
                    local.sort_by_key(|&li| {
                        let gi = heap_items[li];
                        (std::cmp::Reverse(items[gi].alignment), std::cmp::Reverse(items[gi].size), items[gi].address)
                    });
                }
                3 => {
                    // Poorly-shareable / isolated members first, largest ties first.
                    local.sort_by_key(|&li| {
                        let gi = heap_items[li];
                        (share_count[li], std::cmp::Reverse(items[gi].size), items[gi].address)
                    });
                }
                4 => {
                    // Highest compatible share-bytes (big hubs) first so transient targets stack inside.
                    local.sort_by_key(|&li| {
                        let gi = heap_items[li];
                        (std::cmp::Reverse(share_bytes[li]), std::cmp::Reverse(items[gi].size), items[gi].address)
                    });
                }
                5 => {
                    // Title virtual-address order (render-graph creation order).
                    local.sort_by_key(|&li| items[heap_items[li]].address);
                }
                6 => {
                    // Constrained-large-first (large size with few compatible peers) + peer-preserving affinity.
                    local.sort_by_key(|&li| {
                        let gi = heap_items[li];
                        let pressure = (u128::from(items[gi].size) << 16) / (share_count[li] as u128 + 1);
                        (std::cmp::Reverse(pressure), std::cmp::Reverse(items[gi].size), items[gi].address)
                    });
                }
                7 => {
                    // Largest-first with fewest-shares tie-break + max-overlap affinity.
                    local.sort_by_key(|&li| {
                        let gi = heap_items[li];
                        (std::cmp::Reverse(items[gi].size), share_count[li], items[gi].address)
                    });
                }
                8 => {
                    // Dynamic conflict-saturation (DSATUR) order chosen online below.
                }
                _ => unreachable!(),
            }

            let cand_placed = match strat {
                0..=5 => {
                    let global_order: Vec<usize> = local.iter().map(|&li| heap_items[li]).collect();
                    pack_heap_first_fit(items, shares, &global_order)
                }
                6 => pack_heap_affinity(items, &heap_items, &share_bits, words, &local, AffinityMode::PreservePeers),
                7 => pack_heap_affinity(items, &heap_items, &share_bits, words, &local, AffinityMode::MaxOverlap),
                8 => pack_heap_dsatur_affinity(items, &heap_items, &share_bits, &share_count, words),
                _ => unreachable!(),
            };

            let cand_bytes = rounded_heap_size(items, &cand_placed);
            strategy_totals[strat] += cand_bytes;
            if strat == 0 {
                baseline_bytes += cand_bytes;
            }
            if cand_bytes < best_heap_bytes {
                best_heap_bytes = cand_bytes;
                best_name = PACK_STRATEGY_NAMES[strat];
                best_placed = Some(cand_placed);
            }
        }

        let chosen = best_placed.unwrap_or_default();
        for &(from, _, gi) in &chosen {
            offsets[gi] = from;
        }
        best_bytes += best_heap_bytes;
        winners[heap_idx] = best_name;
        placed[heap_idx] = chosen;
    }

    let strategy_bytes = PACK_STRATEGY_NAMES
        .iter()
        .copied()
        .zip(strategy_totals)
        .collect();

    MultiPackResult {
        offsets,
        placed,
        baseline_bytes,
        best_bytes,
        winners,
        strategies_tried: PACK_STRATEGY_NAMES.len(),
        strategy_bytes,
        elapsed_us: started.elapsed().as_micros() as u64,
    }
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
        "memory of the alias pool, shared on the host (on: {}, strict: {}, narrow: {}, init: {}): {members} title objects in it now; \
         layouts made {}, the last of {} members, {} MB with memory of its own each, {} MB in its heaps; host copies \
         placed in a heap since the start: {} textures ({} discard-initialised, {} init-skipped), {} buffers; made with memory of their \
         own: {} not in the layout (made after it), {} of another description than laid out, {} whose placement the host \
         refused (each expected 0); layouts put off because the pages' table was busy {}, heaps refused {}, \
         replaced layouts evicted {}, evictions skipped or failed {}",
        u8::from(crate::cardmem::share_pool()),
        u8::from(crate::perf_flags::alias_share_strict()),
        u8::from(crate::perf_flags::alias_share_narrow()),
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
        c[EVICTED],
        c[NOT_EVICTED],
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
        assert!(!strict.shares.get(0, 1));
        assert!(!strict.shares.get(1, 0));
        assert!(strict.shares.get(0, 2));
        assert!(strict.shares.get(2, 0));
        assert!(!strict.shares.get(1, 2));
        assert!(!strict.shares.get(2, 1));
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
        assert!(relaxed.shares.get(0, 1));
        assert!(relaxed.shares.get(1, 2));
        let (offsets_relaxed, _) = pack_members(&items, &relaxed.shares, 1);
        assert_eq!(offsets_relaxed, vec![0, 0, 0]);
        assert_eq!(compute_member_overlaps(&items, &offsets_relaxed), vec![true, true, true]);
        assert_eq!(count_sharing_textures(&items, &is_tex, &offsets_relaxed), (3, 3));
    }

    fn tex2d_desc(
        format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
        flags: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAGS,
        samples: u32,
    ) -> D3D12_RESOURCE_DESC {
        use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_TEXTURE2D;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 1920,
            Height: 1080,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: samples, Quality: 0 },
            Flags: flags,
            ..Default::default()
        }
    }

    #[test]
    fn share_policy_decision_preserves_defaults_and_honors_narrow() {
        assert_eq!(SharePolicy::decide(false, false), SharePolicy::AnyPage);
        assert_eq!(SharePolicy::decide(true, false), SharePolicy::StrictAll);
        assert_eq!(SharePolicy::decide(false, true), SharePolicy::Narrow);
        assert_eq!(SharePolicy::decide(true, true), SharePolicy::Narrow);
        assert_eq!(SharePolicy::AnyPage.as_str(), "any");
        assert_eq!(SharePolicy::StrictAll.as_str(), "strict");
        assert_eq!(SharePolicy::Narrow.as_str(), "narrow");
    }

    #[test]
    fn narrow_classifies_hdr_colour_reflection_and_packed_radiance_only() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAG_NONE,
        };
        use windows::Win32::Graphics::Dxgi::Common::*;

        let rt_uav = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        for fmt in [
            DXGI_FORMAT_R11G11B10_FLOAT,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            DXGI_FORMAT_R16G16B16A16_TYPELESS,
            DXGI_FORMAT_R32G32B32A32_FLOAT,
            DXGI_FORMAT_R32G32B32A32_TYPELESS,
            DXGI_FORMAT_R9G9B9E5_SHAREDEXP,
        ] {
            assert_eq!(
                narrow_protection_class(&tex2d_desc(fmt, rt_uav, 1)),
                NarrowClass::HdrFloatTexture,
                "expected HDR float texture protected for {fmt:?}"
            );
        }

        // Packed R9G9B9E5-in-R32_UINT reflection/probe UAV (single-sample, non-depth) is protected.
        assert_eq!(
            narrow_protection_class(&tex2d_desc(DXGI_FORMAT_R32_UINT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, 1)),
            NarrowClass::PackedRadianceUav
        );
        // Non-UAV or MSAA R32_UINT is transient.
        assert_eq!(
            narrow_protection_class(&tex2d_desc(DXGI_FORMAT_R32_UINT, D3D12_RESOURCE_FLAG_NONE, 1)),
            NarrowClass::Transient
        );
        assert_eq!(
            narrow_protection_class(&tex2d_desc(DXGI_FORMAT_R32_UINT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, 4)),
            NarrowClass::Transient
        );

        // Buffers, depth/stencil targets, G-buffer UNORM, shadow/motion/mask formats stay transient.
        assert_eq!(narrow_protection_class(&buffer_desc(1 << 20)), NarrowClass::Transient);
        assert_eq!(
            narrow_protection_class(&tex2d_desc(DXGI_FORMAT_D32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, 1)),
            NarrowClass::Transient
        );
        assert_eq!(
            narrow_protection_class(&tex2d_desc(DXGI_FORMAT_R32_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, 1)),
            NarrowClass::Transient
        );
        for fmt in [
            DXGI_FORMAT_R8G8B8A8_UNORM,
            DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
            DXGI_FORMAT_R10G10B10A2_UNORM,
            DXGI_FORMAT_R16G16_FLOAT,
            DXGI_FORMAT_R32_FLOAT,
            DXGI_FORMAT_R32_TYPELESS,
            DXGI_FORMAT_R8_UNORM,
        ] {
            assert_eq!(
                narrow_protection_class(&tex2d_desc(fmt, rt_uav, 1)),
                NarrowClass::Transient,
                "expected transient class for {fmt:?}"
            );
        }
    }

    #[test]
    fn narrow_protects_hdr_and_packed_radiance_while_sharing_transient_partial_pairs() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        };
        use windows::Win32::Graphics::Dxgi::Common::*;

        let rt_uav = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        // 0: previous-frame R11G11B10_FLOAT colour copy (4 pages: p0..p3)
        // 1: transient G-buffer RGBA8_UNORM (4 pages: p1..p4 -> shares 3/4 partial with 0)
        // 2: transient D32_FLOAT depth (4 pages: p2..p5 -> shares 3/4 partial with 1, 2/4 partial with 0)
        // 3: transient scratch BUFFER (2 pages: p0, p1 -> shares 2/2 FULL with 0, 1/2 partial with 1)
        // 4: packed R9G9B9E5-in-R32_UINT reflection UAV (4 pages: p4..p7 -> shares 1/4 partial with 1, 2/4 partial with 2)
        // 5: transient G-buffer RGBA8_UNORM (4 pages: p3..p6 -> shares 3/4 partial with 2, 3/4 partial with 4)
        let descs = vec![
            tex2d_desc(DXGI_FORMAT_R11G11B10_FLOAT, rt_uav, 1),
            tex2d_desc(DXGI_FORMAT_R8G8B8A8_UNORM, rt_uav, 1),
            tex2d_desc(DXGI_FORMAT_D32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, 1),
            buffer_desc(2 * PAGE as u64),
            tex2d_desc(DXGI_FORMAT_R32_UINT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, 1),
            tex2d_desc(DXGI_FORMAT_R8G8B8A8_UNORM, rt_uav, 1),
        ];
        let mut by_page: HashMap<[usize; 2], Vec<usize>> = HashMap::new();
        by_page.insert([0, 0], vec![0, 3]);
        by_page.insert([0, 1], vec![0, 1, 3]);
        by_page.insert([0, 2], vec![0, 1, 2]);
        by_page.insert([0, 3], vec![0, 1, 2, 5]);
        by_page.insert([0, 4], vec![1, 2, 4, 5]);
        by_page.insert([0, 5], vec![2, 4, 5]);
        by_page.insert([0, 6], vec![4, 5]);
        by_page.insert([0, 7], vec![4]);

        let narrow = compute_share_matrix_for_policy(&descs, &by_page, SharePolicy::Narrow);
        let strict = compute_share_matrix_for_policy(&descs, &by_page, SharePolicy::StrictAll);
        let any = compute_share_matrix_for_policy(&descs, &by_page, SharePolicy::AnyPage);

        // Protected HDR colour copy (0): partial pairs with 1, 2, 5 stay DISJOINT; full subset (3) stays SHARED.
        assert!(!narrow.shares.get(0, 1));
        assert!(!narrow.shares.get(0, 2));
        assert!(!narrow.shares.get(0, 5));
        assert!(narrow.shares.get(0, 3));

        // Protected packed-radiance reflection UAV (4): partial pairs with 1, 2, 5 stay DISJOINT.
        assert!(!narrow.shares.get(4, 1));
        assert!(!narrow.shares.get(4, 2));
        assert!(!narrow.shares.get(4, 5));

        // Transient-to-transient partial pairs (1-2, 1-3, 1-5, 2-5) ARE SHARED under Narrow (blocked under StrictAll).
        for (a, b) in [(1, 2), (1, 3), (1, 5), (2, 5)] {
            assert!(narrow.shares.get(a, b), "expected transient pair ({a},{b}) shared under Narrow");
            assert!(any.shares.get(a, b), "expected transient pair ({a},{b}) shared under AnyPage");
            assert!(!strict.shares.get(a, b), "expected partial pair ({a},{b}) disjoint under StrictAll");
        }

        // Exact accounting matches the pairs above.
        assert_eq!(narrow.narrow_stats.protected_hdr_float, 1);
        assert_eq!(narrow.narrow_stats.protected_packed_uav, 1);
        assert_eq!(narrow.narrow_stats.blocked_partial_pairs, 6); // (0,1),(0,2),(0,5),(1,4),(2,4),(4,5)
        assert_eq!(narrow.narrow_stats.shared_partial_pairs, 4); // (1,2),(1,3),(1,5),(2,5)
        assert_eq!(narrow.narrow_stats.shoreline_isolated_pairs, 0);
        assert_eq!(
            narrow.narrow_stats.blocked_partial_pairs + narrow.narrow_stats.shared_partial_pairs,
            narrow.partial.len()
        );
    }

    #[test]
    fn narrow_isolates_asymmetric_shoreline_float_pair_even_on_full_subset() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        };
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R32G32B32A32_FLOAT,
        };

        let storage = tex2d_desc(
            DXGI_FORMAT_R32G32B32A32_FLOAT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            1,
        );
        let target = tex2d_desc(
            DXGI_FORMAT_R11G11B10_FLOAT,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            1,
        );
        // Member 0 (RGBA32F UAV): 4 pages [p0..p3]; Member 1 (R11G11B10 RT+UAV): 2 pages [p0..p1].
        // Even though common == min(4, 2) == 2 (100% of smaller), Narrow isolates the asymmetric shoreline pair.
        let mut by_page_sub: HashMap<[usize; 2], Vec<usize>> = HashMap::new();
        by_page_sub.insert([0, 0], vec![0, 1]);
        by_page_sub.insert([0, 1], vec![0, 1]);
        by_page_sub.insert([0, 2], vec![0]);
        by_page_sub.insert([0, 3], vec![0]);

        let narrow_sub = compute_share_matrix_for_policy(&[storage, target], &by_page_sub, SharePolicy::Narrow);
        assert!(!narrow_sub.shares.get(0, 1));
        assert!(!narrow_sub.shares.get(1, 0));
        assert_eq!(narrow_sub.narrow_stats.shoreline_isolated_pairs, 1);

        // Symmetry check (target first, storage second).
        let narrow_rev = compute_share_matrix_for_policy(&[target, storage], &by_page_sub, SharePolicy::Narrow);
        assert!(!narrow_rev.shares.get(0, 1));
        assert_eq!(narrow_rev.narrow_stats.shoreline_isolated_pairs, 1);

        // When both share ALL of their pages (4 == 4), mutual full overlap is allowed.
        let mut by_page_full: HashMap<[usize; 2], Vec<usize>> = HashMap::new();
        for p in 0..4 {
            by_page_full.insert([0, p], vec![0, 1]);
        }
        let narrow_full = compute_share_matrix_for_policy(&[storage, target], &by_page_full, SharePolicy::Narrow);
        assert!(narrow_full.shares.get(0, 1));
        assert_eq!(narrow_full.narrow_stats.shoreline_isolated_pairs, 0);
    }

    #[test]
    fn narrow_packing_reclaims_heap_memory_compared_to_strict_while_keeping_hdr_disjoint() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        };
        use windows::Win32::Graphics::Dxgi::Common::*;

        let rt_uav = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        // 4 large transient members (each 16 MiB = 256 pages, shifted by 64 pages so every adjacent pair shares 75%)
        // plus 1 persistent R11G11B10_FLOAT colour copy (16 MiB) sharing 50% of its pages with member 0.
        let descs = vec![
            tex2d_desc(DXGI_FORMAT_R8G8B8A8_UNORM, rt_uav, 1),
            tex2d_desc(DXGI_FORMAT_D32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, 1),
            buffer_desc(16 << 20),
            tex2d_desc(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, rt_uav, 1),
            tex2d_desc(DXGI_FORMAT_R11G11B10_FLOAT, rt_uav, 1),
        ];
        let mut by_page: HashMap<[usize; 2], Vec<usize>> = HashMap::new();
        // Transient 0..3 all share at least 1 page with each other (partially: < 100%).
        for p in 0..4usize {
            by_page.insert([0, p], vec![0]);
        }
        for p in 1..5usize {
            by_page.entry([0, p]).or_default().push(1);
        }
        for p in 2..6usize {
            by_page.entry([0, p]).or_default().push(2);
        }
        for p in 3..7usize {
            by_page.entry([0, p]).or_default().push(3);
        }
        // Persistent HDR colour copy (member 4) shares 1 of 4 pages (page 3) with each transient member 0..3.
        for p in [3usize, 10, 11, 12] {
            by_page.entry([0, p]).or_default().push(4);
        }

        let items: Vec<PackItem> = (0..5)
            .map(|i| PackItem {
                address: 0x1000_0000 + i * 0x0100_0000,
                size: 16 << 20,
                alignment: PAGE as u64,
                heap: 0,
            })
            .collect();
        let top_of = |placed: &[Vec<(u64, u64, usize)>]| -> u64 {
            placed.iter().map(|h| h.iter().map(|p| p.1).max().unwrap_or(0)).sum()
        };

        let any = compute_share_matrix_for_policy(&descs, &by_page, SharePolicy::AnyPage);
        let narrow = compute_share_matrix_for_policy(&descs, &by_page, SharePolicy::Narrow);
        let strict = compute_share_matrix_for_policy(&descs, &by_page, SharePolicy::StrictAll);

        let (off_any, placed_any) = pack_members(&items, &any.shares, 1);
        let (off_narrow, placed_narrow) = pack_members(&items, &narrow.shares, 1);
        let (_, placed_strict) = pack_members(&items, &strict.shares, 1);

        let top_any = top_of(&placed_any);
        let top_narrow = top_of(&placed_narrow);
        let top_strict = top_of(&placed_strict);

        // Strict packs all 5 disjointly (80 MiB); Any packs all 5 at offset 0 (16 MiB);
        // Narrow packs transient 0..3 sharing at offset 0 (16 MiB) and keeps HDR copy 4 disjoint at 16 MiB (32 MiB vs 80 MiB).
        assert_eq!(top_any, 16 << 20);
        assert_eq!(top_narrow, 32 << 20);
        assert_eq!(top_strict, 80 << 20);

        // Under Narrow, the HDR colour copy (4) must NOT overlap any partially-shared transient peer (0..4).
        let hdr_start = off_narrow[4];
        let hdr_end = hdr_start + items[4].size;
        for i in 0..4 {
            assert!(
                off_narrow[i] + items[i].size <= hdr_start || hdr_end <= off_narrow[i],
                "HDR copy overlapped partially-shared member {i} under Narrow: {off_narrow:?}"
            );
        }
        // Under AnyPage, member 4 DID overlap member 0 (reproducing the pre-strict bug).
        assert_eq!(off_any[0], off_any[4]);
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
    fn live_overlap_pairs_stop_being_told_past_the_cap() {
        let mut tracker = PoolOverlapTracker::default();
        let shape = [1, 1, 1];
        let first = tracker.apply_list(&[(1, 0x1000, span(1, 0, 0, 4096), Some(1), shape, 0)], 0);
        assert!(first.is_empty());
        let untold_before = OVERLAPS_UNTOLD.load(std::sync::atomic::Ordering::Relaxed);
        let mut told = 0;
        let extra = 5;
        for i in 0..REPORTED_PAIRS_MOST + extra {
            let raw = 10 + i;
            let address = 0x10_0000 + 0x1000 * i;
            let mut updates = vec![(raw, address, span(1, 0, 0, 4096), Some(1), shape, 0)];
            if i > 0 {
                updates.insert(0, (raw - 1, address - 0x1000, span(1, 0, 0, 4096), None, shape, 0));
            }
            told += tracker.apply_list(&updates, i as u64).len();
            // The same pair again is never told twice.
            assert!(tracker.apply_list(&updates[updates.len() - 1..], i as u64).is_empty());
        }
        assert_eq!(told, REPORTED_PAIRS_MOST);
        assert_eq!(tracker.reported_pairs.len(), REPORTED_PAIRS_MOST);
        let untold = OVERLAPS_UNTOLD.load(std::sync::atomic::Ordering::Relaxed) - untold_before;
        assert!(untold >= extra as u64, "untold {untold}");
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

    fn assert_valid_packing(items: &[PackItem], shares: &ShareBits, offsets: &[u64]) {
        assert_eq!(items.len(), offsets.len());
        for i in 0..items.len() {
            let align = items[i].alignment.max(1);
            assert_eq!(
                offsets[i] % align,
                0,
                "item {i} offset {:#x} not aligned to {:#x}",
                offsets[i],
                align
            );
            if items[i].size == 0 {
                continue;
            }
            let a_start = offsets[i];
            let a_end = a_start + items[i].size;
            for j in (i + 1)..items.len() {
                if items[j].heap != items[i].heap || items[j].size == 0 {
                    continue;
                }
                let b_start = offsets[j];
                let b_end = b_start + items[j].size;
                if a_start < b_end && b_start < a_end {
                    assert!(
                        shares.get(i, j) && shares.get(j, i),
                        "forbidden overlap between item {i} [{a_start:#x}..{a_end:#x}) and item {j} [{b_start:#x}..{b_end:#x}) in heap {}",
                        items[i].heap
                    );
                }
            }
        }
    }

    /// Deterministic LCG for reproducible packing stress tests.
    struct TestRng(u64);
    impl TestRng {
        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            self.0
        }
        fn next_usize(&mut self, bound: usize) -> usize {
            ((self.next_u64() >> 16) as usize) % bound.max(1)
        }
    }

    #[test]
    fn first_fit_linear_scan_matches_legacy_pack_members_exactly() {
        let mut rng = TestRng(0x5eed_cafe_1234_5678);
        for &(n, heaps_n, share_pct) in &[(1, 1, 0), (12, 1, 40), (32, 3, 25), (80, 1, 55), (96, 3, 70)] {
            let mut items = Vec::with_capacity(n);
            for i in 0..n {
                let align = if rng.next_usize(6) == 0 { 4 << 20 } else { PAGE as u64 };
                let pages = (rng.next_usize(48) + 1) as u64;
                let size = (pages * PAGE as u64).next_multiple_of(PAGE as u64);
                items.push(PackItem {
                    address: 0x1000_0000 + i * 0x0010_0000,
                    size,
                    alignment: align,
                    heap: rng.next_usize(heaps_n),
                });
            }
            let mut shares = ShareBits::new(n);
            for i in 0..n {
                for j in (i + 1)..n {
                    if rng.next_usize(100) < share_pct {
                        shares.set_pair(i, j);
                    }
                }
            }
            let (legacy_offsets, legacy_placed) = pack_members(&items, &shares, heaps_n);
            let mut fast_offsets = vec![0u64; n];
            let mut fast_total = 0u64;
            let mut legacy_total = 0u64;
            for h in 0..heaps_n {
                let mut order: Vec<usize> = (0..n).filter(|&i| items[i].heap == h).collect();
                order.sort_by_key(|&i| (std::cmp::Reverse(items[i].size), items[i].address));
                let placed_h = pack_heap_first_fit(&items, &shares, &order);
                for &(from, _, idx) in &placed_h {
                    fast_offsets[idx] = from;
                }
                fast_total += rounded_heap_size(&items, &placed_h);
                legacy_total += rounded_heap_size(&items, &legacy_placed[h]);
            }
            assert_eq!(fast_offsets, legacy_offsets, "mismatch for n={n} heaps={heaps_n} pct={share_pct}");
            assert_eq!(fast_total, legacy_total);
            assert_valid_packing(&items, &shares, &fast_offsets);
        }
    }

    #[test]
    fn multi_pack_never_violates_pairwise_safety_and_never_exceeds_baseline() {
        // Edge cases: empty pool, 1 item, and Tier-1 3-heap with an empty heap.
        let empty = pack_members_multi(&[], &ShareBits::new(0), &[], 1);
        assert!(empty.offsets.is_empty());
        assert_eq!(empty.best_bytes, empty.baseline_bytes);

        let one_item = vec![PackItem {
            address: 0x1000,
            size: 2 << 20,
            alignment: PAGE as u64,
            heap: 2,
        }];
        let one_shares = ShareBits::new(1);
        let one_res = pack_members_multi(&one_item, &one_shares, &[(0, 0)], 3);
        assert_eq!(one_res.offsets, vec![0]);
        assert_eq!(one_res.best_bytes, one_res.baseline_bytes);
        assert_valid_packing(&one_item, &one_shares, &one_res.offsets);

        // Stress across diverse densities and multi-heap configurations.
        let mut rng = TestRng(0xbadc_0ffe_e0dd_f00d);
        for &(n, heaps_n, share_pct) in &[
            (24, 1, 0),
            (24, 1, 100),
            (48, 1, 15),
            (64, 1, 35),
            (64, 1, 65),
            (72, 3, 30),
            (96, 3, 50),
        ] {
            let mut items = Vec::with_capacity(n);
            let mut hints = Vec::with_capacity(n);
            for i in 0..n {
                let align = if rng.next_usize(8) == 0 { 4 << 20 } else { PAGE as u64 };
                let pages = (rng.next_usize(80) + 1) as u64;
                items.push(PackItem {
                    address: 0x2000_0000 + i * 0x0010_0000,
                    size: pages * PAGE as u64,
                    alignment: align,
                    heap: rng.next_usize(heaps_n),
                });
                hints.push((0u32, rng.next_usize(512) as u64));
            }
            let mut shares = ShareBits::new(n);
            for i in 0..n {
                for j in (i + 1)..n {
                    if rng.next_usize(100) < share_pct {
                        shares.set_pair(i, j);
                    }
                }
            }

            let res1 = pack_members_multi(&items, &shares, &hints, heaps_n);
            let res2 = pack_members_multi(&items, &shares, &hints, heaps_n);
            assert_eq!(res1.offsets, res2.offsets, "multi-pack must be deterministic");
            assert_eq!(res1.best_bytes, res2.best_bytes);
            assert_eq!(res1.winners, res2.winners);
            assert!(
                res1.best_bytes <= res1.baseline_bytes,
                "best {} exceeded baseline {} for n={n} heaps={heaps_n} pct={share_pct}",
                res1.best_bytes,
                res1.baseline_bytes
            );
            let recomputed: u64 = res1.placed.iter().map(|h| rounded_heap_size(&items, h)).sum();
            assert_eq!(res1.best_bytes, recomputed);
            assert_valid_packing(&items, &shares, &res1.offsets);
        }
    }

    #[test]
    fn multi_pack_reclaims_vram_from_alignment_holes_and_fragmented_cliques() {
        const MIB: u64 = 1 << 20;

        // Case A: 4 MiB-aligned MSAA targets interleaved with 64 KiB-aligned targets
        // (all disjoint, total 32 MiB):
        //   Largest-first: 9 MiB [0..9), 8 MiB MSAA [12..20), 8 MiB MSAA [20..28),
        //                  7 MiB [28..35) -> rounds to 36 MiB (3 MiB hole at [9..12)).
        //   Alignment-first: 8 MiB MSAA [0..8), 8 MiB MSAA [8..16), 9 MiB [16..25),
        //                    7 MiB [25..32) -> 32 MiB exact (saves 4 MiB).
        let align_items = vec![
            PackItem { address: 0x1000, size: 9 * MIB, alignment: PAGE as u64, heap: 0 },
            PackItem { address: 0x2000, size: 8 * MIB, alignment: 4 * MIB, heap: 0 },
            PackItem { address: 0x3000, size: 8 * MIB, alignment: 4 * MIB, heap: 0 },
            PackItem { address: 0x4000, size: 7 * MIB, alignment: PAGE as u64, heap: 0 },
        ];
        let align_shares = ShareBits::new(4);
        let align_hints = vec![(0, 0), (0, 144), (0, 272), (0, 400)];
        let align_res = pack_members_multi(&align_items, &align_shares, &align_hints, 1);
        assert_eq!(align_res.baseline_bytes, 36 * MIB);
        assert_eq!(align_res.best_bytes, 32 * MIB);
        assert_valid_packing(&align_items, &align_shares, &align_res.offsets);

        // Case B: Clique fragmentation where largest-first puts two mutually-compatible
        // large targets on top of each other and locks out their exclusive partners!
        // T0 (16 MiB) shares with T1 (16 MiB) and T2 (14 MiB).
        // T1 (16 MiB) shares with T0 (16 MiB) and T3 (14 MiB).
        // T2 (14 MiB) shares ONLY with T0.
        // T3 (14 MiB) shares ONLY with T1.
        // Largest-first: T0 [0..16), T1 [0..16) (shares with T0!), then T2 conflicts with T1 -> [16..30),
        // then T3 conflicts with T0 and T2 -> [30..44) => 44 MiB!
        // Fewest-shares / affinity discovers the staggered packing:
        //   T2 [0..14), T0 [0..16), T1 [14..30), T3 [16..30) => 30 MiB!
        // Every overlap ({T0,T2}, {T0,T1}, {T1,T3}) is allowed; saves 14 MiB (31.8%)!
        let clique_items = vec![
            PackItem { address: 0x1000, size: 16 * MIB, alignment: PAGE as u64, heap: 0 }, // T0
            PackItem { address: 0x2000, size: 16 * MIB, alignment: PAGE as u64, heap: 0 }, // T1
            PackItem { address: 0x3000, size: 14 * MIB, alignment: PAGE as u64, heap: 0 }, // T2
            PackItem { address: 0x4000, size: 14 * MIB, alignment: PAGE as u64, heap: 0 }, // T3
        ];
        let mut clique_shares = ShareBits::new(4);
        for &(a, b) in &[(0, 1), (0, 2), (1, 3)] {
            clique_shares.set_pair(a, b);
        }
        // Console physical pages had {T0, T2} at page 0 and {T1, T3} at page 256.
        let clique_hints = vec![(0, 0), (0, 256), (0, 0), (0, 256)];
        let clique_res = pack_members_multi(&clique_items, &clique_shares, &clique_hints, 1);
        assert_eq!(clique_res.baseline_bytes, 44 * MIB);
        assert_eq!(clique_res.best_bytes, 30 * MIB);
        assert_valid_packing(&clique_items, &clique_shares, &clique_res.offsets);
    }

    #[test]
    fn multi_pack_composes_with_strict_and_narrow_style_share_matrices() {
        const MIB: u64 = 1 << 20;
        // Build physical page mappings for 7 members:
        //   0 (HDR A, 16 MiB): pages 0..256
        //   1 (HDR B, 16 MiB): pages 256..512
        //   2 (Transient X, 16 MiB): pages 0..128 + 256..384 (50% with 0, 50% with 1)
        //   3 (Transient Y, 14 MiB): pages 0..224 (100% of Y inside 0)
        //   4 (Transient Z, 14 MiB): pages 256..480 (100% of Z inside 1)
        //   5 (Transient W, 16 MiB): pages 0..128 + 256..384 (100% with X, 50% with 0 & 1)
        //   6 (HDR C, 12 MiB): pages 0..192 (100% inside 0, 67% with X)
        let mut by_page: HashMap<[usize; 2], Vec<usize>> = HashMap::new();
        let mut add_pages = |member: usize, ranges: &[std::ops::Range<usize>]| {
            for r in ranges {
                for p in r.clone() {
                    by_page.entry([0, p]).or_default().push(member);
                }
            }
        };
        add_pages(0, &[0..256]);
        add_pages(1, &[256..512]);
        add_pages(2, &[0..128, 256..384]);
        add_pages(3, &[0..224]);
        add_pages(4, &[256..480]);
        add_pages(5, &[0..128, 256..384]);
        add_pages(6, &[0..192]);

        let items = vec![
            PackItem { address: 0x1000, size: 16 * MIB, alignment: PAGE as u64, heap: 0 },
            PackItem { address: 0x2000, size: 16 * MIB, alignment: PAGE as u64, heap: 0 },
            PackItem { address: 0x3000, size: 16 * MIB, alignment: PAGE as u64, heap: 0 },
            PackItem { address: 0x4000, size: 14 * MIB, alignment: PAGE as u64, heap: 0 },
            PackItem { address: 0x5000, size: 14 * MIB, alignment: PAGE as u64, heap: 0 },
            PackItem { address: 0x6000, size: 16 * MIB, alignment: PAGE as u64, heap: 0 },
            PackItem { address: 0x7000, size: 12 * MIB, alignment: PAGE as u64, heap: 0 },
        ];
        let hints = vec![(0, 0), (0, 256), (0, 0), (0, 0), (0, 256), (0, 0), (0, 0)];

        // 1. Full strict (min = 1.0): HDR targets 0, 1, 6 cannot partially overlap 2 or 5.
        let strict = compute_share_matrix(items.len(), &by_page, 1.0);
        assert!(!strict.shares.get(0, 2) && !strict.shares.get(1, 2) && !strict.shares.get(6, 2));
        let res_strict = pack_members_multi(&items, &strict.shares, &hints, 1);
        assert!(res_strict.best_bytes <= res_strict.baseline_bytes);
        assert_valid_packing(&items, &strict.shares, &res_strict.offsets);

        // 2. Narrow-style matrix (HDR members 0, 1, 6 stay strict; transient members 2, 3, 4, 5 share on any page).
        let is_hdr = [true, true, false, false, false, false, true];
        let mut narrow_shares = ShareBits::new(items.len());
        for (&(i, j), &n) in &strict.common {
            let small = strict.own_pages[i].min(strict.own_pages[j]).max(1);
            let allowed = if is_hdr[i] || is_hdr[j] { n >= small } else { n > 0 };
            if allowed {
                narrow_shares.set_pair(i, j);
            }
        }
        assert!(!narrow_shares.get(0, 2) && !narrow_shares.get(1, 2) && !narrow_shares.get(6, 2));
        assert!(narrow_shares.get(2, 3) && narrow_shares.get(2, 4));
        let res_narrow = pack_members_multi(&items, &narrow_shares, &hints, 1);
        assert!(res_narrow.best_bytes <= res_narrow.baseline_bytes);
        assert!(res_narrow.best_bytes <= res_strict.best_bytes);
        assert_valid_packing(&items, &narrow_shares, &res_narrow.offsets);

        // 3. Legacy loose (min = 0.0).
        let loose = compute_share_matrix(items.len(), &by_page, 0.0);
        let res_loose = pack_members_multi(&items, &loose.shares, &hints, 1);
        assert!(res_loose.best_bytes <= res_loose.baseline_bytes);
        assert_valid_packing(&items, &loose.shares, &res_loose.offsets);
    }

    #[test]
    fn multi_pack_synthetic_1080p_and_1440p_pools_respect_safety_and_save_memory() {
        // Synthetic physical-page-backed alias pools scaled to the measured 1080p Series S
        // (644 members over 360 MiB of physical pages) and 1440p (~820 members over 720 MiB)
        // pools: simulates multi-pass frame-graph allocations with persistent HDR/history
        // targets, 4 MiB MSAA targets, and fragmented transient resources.
        fn simulate_pool(seed: u64, n_members: usize, phys_pages: usize, scale_num: usize, scale_den: usize) {
            let mut rng = TestRng(seed);
            let mut by_page: HashMap<[usize; 2], Vec<usize>> = HashMap::new();
            let mut items = Vec::with_capacity(n_members);
            let mut hints = Vec::with_capacity(n_members);

            // Simulate 8 frame-graph epochs sharing the physical page arena, plus persistent targets.
            let persistent_end = phys_pages / 4;
            let mut cursor_persistent = 0usize;
            for i in 0..n_members {
                let is_msaa = i % 37 == 5;
                let align = if is_msaa { 4 << 20 } else { PAGE as u64 };
                let base_pages = match i % 20 {
                    0 => 192,      // ~12 MiB @ 1080p
                    1..=2 => 112,  // ~7 MiB
                    3..=6 => 48,   // ~3 MiB
                    7..=12 => 16,  // ~1 MiB
                    _ => 4,        // 256 KiB
                };
                let pages = ((base_pages * scale_num) / scale_den).clamp(1, phys_pages / 4);
                let host_size = ((pages as u64) * PAGE as u64).next_multiple_of(PAGE as u64);

                let min_p = if i < n_members / 10 && cursor_persistent + pages <= persistent_end {
                    // Persistent cross-frame targets occupy mostly disjoint pages with partial overlaps.
                    let start = cursor_persistent;
                    cursor_persistent += pages;
                    for p in start..(start + pages) {
                        by_page.entry([0, p]).or_default().push(i);
                    }
                    start as u64
                } else {
                    // Transient pass targets mapped in 1 or 2 physical runs (producing both full & partial overlaps).
                    let run_arena = phys_pages.saturating_sub(pages).max(1);
                    let start1 = rng.next_usize(run_arena);
                    let split = if rng.next_usize(3) == 0 && pages >= 4 {
                        pages / 2
                    } else {
                        pages
                    };
                    for p in start1..(start1 + split) {
                        by_page.entry([0, p]).or_default().push(i);
                    }
                    let mut min_p = start1;
                    if split < pages {
                        let rem = pages - split;
                        let start2 = rng.next_usize(phys_pages.saturating_sub(rem).max(1));
                        for p in start2..(start2 + rem) {
                            let entry = by_page.entry([0, p]).or_default();
                            if entry.last().copied() != Some(i) {
                                entry.push(i);
                            }
                        }
                        min_p = min_p.min(start2);
                    }
                    min_p as u64
                };

                items.push(PackItem {
                    address: 0x2_0000_0000 + i * 0x0040_0000,
                    size: host_size,
                    alignment: align,
                    heap: 0,
                });
                hints.push((0u32, min_p));
            }

            for min in [1.0f64, 0.0f64] {
                let analysis = compute_share_matrix(n_members, &by_page, min);
                let res = pack_members_multi(&items, &analysis.shares, &hints, 1);
                assert!(
                    res.best_bytes <= res.baseline_bytes,
                    "seed={seed:#x} min={min}: best {} > baseline {}",
                    res.best_bytes,
                    res.baseline_bytes
                );
                assert_valid_packing(&items, &analysis.shares, &res.offsets);
            }
        }

        // 1080p Series S scale (644 members, 360 MiB physical arena).
        simulate_pool(0x1080_5e11_e550_0001, 644, 5760, 1, 1);
        // 1440p scale (768 members, 640 MiB physical arena, ~1.78x texture sizes).
        simulate_pool(0x1440_5e11_e550_0002, 768, 10240, 16, 9);
    }
}

#[cfg(test)]
mod kind_tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAGS,
    };

    fn texture(flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Flags: flags, ..Default::default() }
    }

    /// On a host whose heaps hold one kind, a member with the render target
    /// flag added to its unordered access goes to the targets' heap.
    #[test]
    fn a_member_with_the_render_target_flag_goes_to_the_targets_heap() {
        let unordered = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        assert_eq!(kind(&texture(unordered)), 1);
        assert_eq!(kind(&texture(D3D12_RESOURCE_FLAGS(unordered.0 | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0))), 0);
        assert_eq!(kind(&buffer_desc(1 << 16)), 2);
    }

    /// The pool places a copy only where the description it is asked for has
    /// the flags of the member's, so the flag added to one must be added to
    /// the other.
    #[test]
    fn the_flags_of_a_description_tell_two_members_apart() {
        let unordered = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let flagged = texture(D3D12_RESOURCE_FLAGS(unordered.0 | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0));
        assert!(same(&flagged, &flagged));
        assert!(!same(&flagged, &texture(unordered)));
    }

    /// Adding `ALLOW_RENDER_TARGET` to clearable UAV alias-pool textures must
    /// keep `XIAOHU_ALIAS_SHARE_NARROW`'s shoreline float pair isolation intact.
    #[test]
    fn narrow_shoreline_pair_stays_isolated_with_clearable_rt_flag() {
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R32G32B32A32_FLOAT,
        };
        let rt_uav = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let storage_promoted = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
            Flags: rt_uav,
            ..Default::default()
        };
        let target = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Format: DXGI_FORMAT_R11G11B10_FLOAT,
            Flags: rt_uav,
            ..Default::default()
        };
        assert!(is_shoreline_float_pair(&storage_promoted, &target));
        assert!(is_shoreline_float_pair(&target, &storage_promoted));
    }

    fn tex2d_desc(
        format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
        flags: D3D12_RESOURCE_FLAGS,
        samples: u32,
    ) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 1024,
            Height: 1024,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: samples, Quality: 0 },
            Flags: flags,
            ..Default::default()
        }
    }

    /// Persistent textures (read-only / copy-uploaded palettes or textures created
    /// in an explicit defined initial layout) must never share heap memory with
    /// transient render targets even when console physical pages overlap 100%.
    #[test]
    fn persistent_readonly_and_defined_layout_textures_are_never_aliased() {
        use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_NONE;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;

        let rt_uav = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let transient_a = tex2d_desc(DXGI_FORMAT_R8G8B8A8_UNORM, rt_uav, 1);
        let transient_b = tex2d_desc(DXGI_FORMAT_R8G8B8A8_UNORM, rt_uav, 1);
        let readonly_palette = tex2d_desc(DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_NONE, 1);
        let defined_layout_tex = tex2d_desc(DXGI_FORMAT_R8G8B8A8_UNORM, rt_uav, 1);
        let buf = buffer_desc(4 << 20);

        let descs = [transient_a, transient_b, readonly_palette, defined_layout_tex, buf];
        let layouts = [
            crate::barriers::LAYOUT_UNDEFINED,
            crate::barriers::LAYOUT_UNDEFINED,
            crate::barriers::LAYOUT_UNDEFINED,
            crate::barriers::LAYOUT_SHADER_RESOURCE,
            crate::barriers::LAYOUT_UNDEFINED,
        ];

        assert!(persistent_exclusion_reason(&transient_a, layouts[0]).is_none());
        assert!(persistent_exclusion_reason(&transient_b, layouts[1]).is_none());
        assert!(persistent_exclusion_reason(&readonly_palette, layouts[2]).is_some());
        assert!(persistent_exclusion_reason(&defined_layout_tex, layouts[3]).is_some());
        assert!(persistent_exclusion_reason(&buf, layouts[4]).is_none());
        // LAYOUT_COMMON writable textures are not statically excluded (to avoid
        // VRAM blow-up), whereas explicit read/write initial layouts are.
        assert!(persistent_exclusion_reason(&transient_a, crate::barriers::LAYOUT_COMMON).is_none());

        // All five members share the exact same 4 physical pages on the console.
        let mut by_page: HashMap<[usize; 2], Vec<usize>> = HashMap::new();
        for p in 0..4 {
            by_page.insert([0, p], vec![0, 1, 2, 3, 4]);
        }

        for policy in [SharePolicy::AnyPage, SharePolicy::StrictAll, SharePolicy::Narrow] {
            let analysis = compute_share_matrix_with_layouts(&descs, &layouts, &by_page, policy);
            // Transient targets may still share with each other and the buffer.
            assert!(analysis.shares.get(0, 1), "policy {policy:?}");
            assert!(analysis.shares.get(0, 4), "policy {policy:?}");
            // Neither persistent texture may share with ANY other member.
            for persistent in [2usize, 3] {
                for other in 0..descs.len() {
                    assert!(
                        !analysis.shares.get(persistent, other) && !analysis.shares.get(other, persistent),
                        "persistent member {persistent} must not alias {other} under {policy:?}"
                    );
                }
            }

            // Pack and verify disjoint heap spans for both persistent textures.
            let items: Vec<PackItem> = (0..descs.len())
                .map(|i| PackItem {
                    address: 0x269ca_0000 + i * 0x40_0000,
                    size: 4 << 20,
                    alignment: 64 << 10,
                    heap: 0,
                })
                .collect();
            let (offsets, _) = pack_members(&items, &analysis.shares, 1);
            let overlaps = compute_member_overlaps(&items, &offsets);
            assert!(overlaps[0] && overlaps[1], "transients share heap bytes");
            assert!(!overlaps[2], "read-only palette must be disjoint in heap");
            assert!(!overlaps[3], "defined-initial-layout texture must be disjoint in heap");
        }
    }

    #[test]
    fn strict_policy_also_isolates_asymmetric_shoreline_float_pair() {
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R32G32B32A32_FLOAT,
        };

        let storage = tex2d_desc(
            DXGI_FORMAT_R32G32B32A32_FLOAT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            1,
        );
        let target = tex2d_desc(
            DXGI_FORMAT_R11G11B10_FLOAT,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            1,
        );
        let mut by_page_sub: HashMap<[usize; 2], Vec<usize>> = HashMap::new();
        by_page_sub.insert([0, 0], vec![0, 1]);
        by_page_sub.insert([0, 1], vec![0, 1]);
        by_page_sub.insert([0, 2], vec![0]);
        by_page_sub.insert([0, 3], vec![0]);

        let strict_sub = compute_share_matrix_for_policy(&[storage, target], &by_page_sub, SharePolicy::StrictAll);
        assert!(!strict_sub.shares.get(0, 1));
        assert!(!strict_sub.shares.get(1, 0));
        assert_eq!(strict_sub.narrow_stats.shoreline_isolated_pairs, 1);

        let mut by_page_full: HashMap<[usize; 2], Vec<usize>> = HashMap::new();
        for p in 0..4 {
            by_page_full.insert([0, p], vec![0, 1]);
        }
        let strict_full = compute_share_matrix_for_policy(&[storage, target], &by_page_full, SharePolicy::StrictAll);
        assert!(strict_full.shares.get(0, 1));
        assert_eq!(strict_full.narrow_stats.shoreline_isolated_pairs, 0);
    }

    /// Simulates a texture written once and left in `SHADER_RESOURCE` across
    /// frames while an overlapping transient target activates on the next frame:
    /// `PoolOverlapTracker` must catch the exact pair without false-positiving
    /// on normal same-list or cross-list `UNDEFINED` handoffs.
    #[test]
    fn overlap_tracker_detects_cross_frame_persistent_live_overlap_without_same_list_false_positives() {
        let mut tracker = PoolOverlapTracker::default();
        let span_a = PoolSpan { pool_id: 1, heap: 0, offset: 0, size: 4 << 20, has_overlap: true };
        let span_b = PoolSpan { pool_id: 1, heap: 0, offset: 2 << 20, size: 4 << 20, has_overlap: true };
        let span_c = PoolSpan { pool_id: 1, heap: 0, offset: 8 << 20, size: 4 << 20, has_overlap: false };

        // 1. Frame 1: A goes live, then same list ends A -> UNDEFINED and activates B.
        // Post-list state: A is None (all UNDEFINED), B is live (RT). Zero conflicts.
        let c1 = tracker.apply_list(
            &[
                (100, 0x2b0d5_0000, span_a, None, [12, 1, 1], 0x5),
                (200, 0x2800d_0000, span_b, Some(crate::barriers::LAYOUT_RENDER_TARGET), [1, 1, 1], 0x5),
            ],
            1,
        );
        assert!(c1.is_empty());

        // 2. Frame 1 list 2: B is released (UNDEFINED), then list 3 activates A in SR. Zero conflicts.
        assert!(tracker
            .apply_list(&[(200, 0x2800d_0000, span_b, None, [1, 1, 1], 0x5)], 1)
            .is_empty());
        assert!(tracker
            .apply_list(
                &[(100, 0x2b0d5_0000, span_a, Some(crate::barriers::LAYOUT_SHADER_RESOURCE), [12, 1, 1], 0x5)],
                10,
            )
            .is_empty());

        // 3. Disjoint texture C activating never conflicts with A.
        assert!(tracker
            .apply_list(
                &[(300, 0x29000_0000, span_c, Some(crate::barriers::LAYOUT_RENDER_TARGET), [1, 1, 1], 0x5)],
                10,
            )
            .is_empty());

        // 4. Frame 11: A was NEVER transitioned back to UNDEFINED (persists across frames),
        // and overlapping transient B activates -> exact conflict reported once.
        let c2 = tracker.apply_list(
            &[(200, 0x2800d_0000, span_b, Some(crate::barriers::LAYOUT_RENDER_TARGET), [1, 1, 1], 0x5)],
            11,
        );
        assert_eq!(c2.len(), 1);
        assert_eq!(c2[0].existing.address, 0x2b0d5_0000);
        assert_eq!(c2[0].existing.first_live_frame, 10);
        assert_eq!(c2[0].incoming.address, 0x2800d_0000);
        assert_eq!(c2[0].incoming.last_seen_frame, 11);

        // 5. Deduplicated once per pair on Frame 12.
        let c3 = tracker.apply_list(
            &[(200, 0x2800d_0000, span_b, Some(crate::barriers::LAYOUT_RENDER_TARGET), [1, 1, 1], 0x5)],
            12,
        );
        assert!(c3.is_empty());

        // 6. Drop cleanup removes raw pointer from live map.
        tracker.remove(100);
        assert!(!tracker.live.contains_key(&100));
    }

    /// What a picture can show of an overlap: the earlier texture used again
    /// with what it held after the later one took its memory. Not one let go
    /// or taken anew, which is how the title uses nearly every pair.
    #[test]
    fn a_texture_used_after_another_took_its_memory_is_told_once() {
        const READ: Option<u32> = Some(crate::barriers::LAYOUT_SHADER_RESOURCE);
        let span = |offset| PoolSpan { pool_id: 1, heap: 0, offset, size: 4 << 20, has_overlap: true };
        let a = |layout| (100, 0xa_0000, span(0), layout, [1, 1, 1], 0x5);
        let b = |layout| (200, 0xb_0000, span(2 << 20), layout, [1, 1, 1], 0x5);
        let mut tracker = PoolOverlapTracker::default();
        let mut list = |update, anew: bool, frame| {
            let (conflicts, used) = tracker.apply(&[update], &[anew], frame);
            (conflicts.len(), used.into_iter().map(|u| (u.texture.address, u.by)).collect::<Vec<_>>())
        };
        // A is taken and used; B is taken over it.
        assert_eq!(list(a(READ), true, 1), (0, vec![]));
        assert_eq!(list(a(READ), false, 1), (0, vec![]));
        assert_eq!(list(b(READ), true, 1), (1, vec![]));
        // Let go, or taken anew first: nothing of B's is read as A's.
        assert_eq!(list(a(None), false, 1), (0, vec![]));
        assert_eq!(list(b(None), false, 1), (0, vec![]));
        for frame in 2..4 {
            assert_eq!(list(a(READ), true, frame), (0, vec![]));
            assert_eq!(list(b(READ), true, frame), (0, vec![]));
            assert_eq!(list(b(READ), false, frame), (0, vec![]));
        }
        // A used as it was left: told, once.
        assert_eq!(list(a(READ), false, 4), (0, vec![(0xa_0000, 0xb_0000)]));
        assert_eq!(list(a(READ), false, 4), (0, vec![]));
        assert_eq!(list(b(READ), true, 5), (0, vec![]));
        assert_eq!(list(a(READ), false, 5), (0, vec![]));
        // Both taken by one list, B after A: what B holds is its own.
        let mut tracker = PoolOverlapTracker::default();
        assert_eq!(tracker.apply(&[a(READ), b(READ)], &[true, true], 1).0.len(), 1);
        assert!(tracker.apply(&[b(READ)], &[false], 2).1.is_empty());
        assert_eq!(tracker.apply(&[a(READ)], &[false], 2).1.len(), 1);
    }

    /// Pool #1's 2048x2048 12-mip colour compositing textures (both `f28` UNORM
    /// and `f27` typeless sRGB, `flags=0x5`) stay live in `LAYOUT_COMMON` across
    /// frames after load and must be excluded at layout time, while transient
    /// multi-mip targets (bloom/envmap/partial pyramids/depth) remain eligible.
    #[test]
    fn full_mip_compositing_textures_are_excluded_without_excluding_transient_pyramids() {
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R32_TYPELESS,
            DXGI_FORMAT_R8G8B8A8_TYPELESS, DXGI_FORMAT_R8G8B8A8_UNORM,
        };

        let rt_uav = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let shaped = |w: u64, h: u32, mips: u16, fmt, flags| D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: w,
            Height: h,
            DepthOrArraySize: 1,
            MipLevels: mips,
            Format: fmt,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: flags,
            ..Default::default()
        };

        let u = crate::barriers::LAYOUT_UNDEFINED;
        let comp_unorm = shaped(2048, 2048, 12, DXGI_FORMAT_R8G8B8A8_UNORM, rt_uav);
        let comp_srgb_typeless = shaped(2048, 2048, 12, DXGI_FORMAT_R8G8B8A8_TYPELESS, rt_uav);
        let comp_1024 = shaped(1024, 1024, 11, DXGI_FORMAT_R8G8B8A8_UNORM, rt_uav);
        let comp_4096 = shaped(4096, 4096, 13, DXGI_FORMAT_R8G8B8A8_TYPELESS, rt_uav);

        assert!(persistent_exclusion_reason(&comp_unorm, u).is_some());
        assert!(persistent_exclusion_reason(&comp_srgb_typeless, u).is_some());
        assert!(persistent_exclusion_reason(&comp_1024, u).is_some());
        assert!(persistent_exclusion_reason(&comp_4096, u).is_some());

        // Transient multi-mip pyramids, single-mip large RTs, and depth targets stay shareable.
        let bloom_pyramid = shaped(960, 544, 6, DXGI_FORMAT_R11G11B10_FLOAT, rt_uav);
        let small_mips = shaped(512, 512, 10, DXGI_FORMAT_R16G16B16A16_FLOAT, rt_uav);
        let partial_1024 = shaped(1024, 1024, 6, DXGI_FORMAT_R8G8B8A8_UNORM, rt_uav);
        let single_mip_2048 = shaped(2048, 2048, 1, DXGI_FORMAT_R8G8B8A8_UNORM, rt_uav);
        let depth_2048 = shaped(2048, 2048, 12, DXGI_FORMAT_R32_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
        for transient in [bloom_pyramid, small_mips, partial_1024, single_mip_2048, depth_2048] {
            assert!(persistent_exclusion_reason(&transient, u).is_none());
        }

        // Even when a compositing texture shares 100% of a smaller transient's pages,
        // compute_share_matrix_with_layouts forces them disjoint under every policy.
        let descs = [comp_srgb_typeless, bloom_pyramid, single_mip_2048];
        let layouts = [u, u, u];
        let mut by_page: HashMap<[usize; 2], Vec<usize>> = HashMap::new();
        for p in 0..4 {
            by_page.insert([0, p], vec![0, 1, 2]);
        }
        for policy in [SharePolicy::AnyPage, SharePolicy::StrictAll, SharePolicy::Narrow] {
            let analysis = compute_share_matrix_with_layouts(&descs, &layouts, &by_page, policy);
            assert!(!analysis.shares.get(0, 1) && !analysis.shares.get(1, 0), "policy {policy:?}");
            assert!(!analysis.shares.get(0, 2) && !analysis.shares.get(2, 0), "policy {policy:?}");
            assert!(analysis.shares.get(1, 2) && analysis.shares.get(2, 1), "policy {policy:?}");
        }
    }

    /// Excluded persistent textures return `None` from `lookup_place` (so they
    /// allocate lazy committed memory on first use) without bumping `COUNT[LATE]`.
    #[test]
    fn excluded_address_returns_none_from_lookup_place_without_bumping_late_counter() {
        let mut excluded = HashSet::new();
        excluded.insert(0x2b783_0000);
        let layout = Layout {
            id: 1,
            range: (0x269ca_0000, 0x2cfe1_0000),
            placement: 1,
            heaps: Vec::new(),
            places: HashMap::new(),
            excluded,
        };
        let desc = D3D12_RESOURCE_DESC::default();
        let late_before = COUNT[LATE].load(Relaxed);
        let unlike_before = COUNT[UNLIKE].load(Relaxed);
        assert!(lookup_place(&layout, 0x2b783_0000, &desc).is_none());
        assert_eq!(COUNT[LATE].load(Relaxed), late_before);
        assert_eq!(COUNT[UNLIKE].load(Relaxed), unlike_before);
    }

    #[test]
    fn collect_placed_texture_objects_keeps_only_placed_textures_and_skips_excluded_and_buffers() {
        use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_TEXTURE2D;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};

        let tex_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let other_desc = D3D12_RESOURCE_DESC { Width: 512, ..tex_desc };
        let buf_d = buffer_desc(65536);

        let range = (0x2000_0000usize, 0x3000_0000usize);
        let addr_trigger = 0x2001_0000;
        let addr_placed_a = 0x2002_0000;
        let addr_buf = 0x2003_0000;
        let addr_excluded_comp = 0x2004_0000;
        let addr_unbacked = 0x2005_0000;
        let addr_placed_b = 0x2006_0000;

        let mut places = HashMap::new();
        for (addr, d) in [
            (addr_trigger, tex_desc),
            (addr_placed_a, tex_desc),
            (addr_buf, buf_d),
            (addr_placed_b, tex_desc),
        ] {
            places.insert(
                addr,
                Place {
                    heap: 0,
                    offset: 0,
                    size: 65536,
                    has_overlap: false,
                    desc: d,
                },
            );
        }
        let mut excluded = HashSet::new();
        excluded.insert(addr_excluded_comp);

        let layout = Layout {
            id: 1,
            range,
            placement: 1,
            heaps: Vec::new(),
            places,
            excluded,
        };

        let mut members = BTreeMap::new();
        for (addr, obj, d) in [
            (addr_trigger, 0x101, tex_desc),
            (addr_placed_a, 0x102, tex_desc),
            (addr_buf, 0x103, buf_d),
            (addr_excluded_comp, 0x104, tex_desc),
            (addr_unbacked, 0x105, tex_desc),
            (addr_placed_b, 0x106, tex_desc),
        ] {
            members.insert(
                addr,
                Member {
                    object: obj,
                    end: addr + 65536,
                    desc: d,
                    casts: Box::default(),
                    initial_layout: crate::barriers::LAYOUT_UNDEFINED,
                },
            );
        }

        let collected = collect_placed_texture_objects(&layout, &members, range, addr_trigger);
        assert_eq!(collected, vec![0x102, 0x106]);

        assert_eq!(classify_layout_member(&layout, addr_placed_a, &tex_desc), PoolStatus::Placed);
        assert_eq!(
            classify_layout_member(&layout, addr_placed_a, &other_desc),
            PoolStatus::PoolIneligible,
            "mismatched desc must not be reported as Placed"
        );
        assert_eq!(
            classify_layout_member(&layout, addr_excluded_comp, &tex_desc),
            PoolStatus::PoolIneligible,
            "excluded compositing texture must stay PoolIneligible"
        );
        assert_eq!(
            classify_layout_member(&layout, addr_unbacked, &tex_desc),
            PoolStatus::PoolIneligible,
            "unbacked pool member must stay PoolIneligible"
        );
    }

    #[test]
    fn small_tex_align_eligibility_and_packing_saves_heap_bytes() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            D3D12_TEXTURE_LAYOUT_UNKNOWN,
        };
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};

        let small_uav = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: 32,
            Height: 32,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        };
        assert!(small_tex_align_eligible(&small_uav, 64 << 10));
        assert!(small_tex_align_eligible(&small_uav, SMALL_MOST));
        assert!(!small_tex_align_eligible(&small_uav, SMALL_MOST + 1));

        // RT, DS, MSAA, buffers, explicit alignment, and non-UNKNOWN layouts are excluded.
        let rt = D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, ..small_uav };
        let ds = D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, ..small_uav };
        let msaa = D3D12_RESOURCE_DESC { SampleDesc: DXGI_SAMPLE_DESC { Count: 4, Quality: 0 }, ..small_uav };
        let row_major = D3D12_RESOURCE_DESC { Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..small_uav };
        let aligned = D3D12_RESOURCE_DESC { Alignment: PAGE as u64, ..small_uav };
        assert!(!small_tex_align_eligible(&rt, 64 << 10));
        assert!(!small_tex_align_eligible(&ds, 64 << 10));
        assert!(!small_tex_align_eligible(&msaa, 64 << 10));
        assert!(!small_tex_align_eligible(&row_major, 64 << 10));
        assert!(!small_tex_align_eligible(&aligned, 64 << 10));
        assert!(!small_tex_align_eligible(&buffer_desc(4096), 64 << 10));
        // Oversized mip0 (> 16 small tiles) is pre-screened out even when default_size <= SMALL_MOST.
        let wide_mip0 = D3D12_RESOURCE_DESC { Width: 129, Height: 128, ..small_uav };
        assert!(!small_tex_align_eligible(&wide_mip0, SMALL_MOST));

        // Switch OFF never probes and preserves 64 KiB placement.
        let mut probed = false;
        let off = choose_pool_texture_alloc(&small_uav, 64 << 10, 64 << 10, false, || {
            probed = true;
            Some((4 << 10, SMALL_ALIGN))
        });
        assert!(!probed);
        assert_eq!(off, (64 << 10, PAGE as u64, 0, 0));

        // Switch ON accepts 4 KiB when device agrees and shrinks the allocation.
        let on = choose_pool_texture_alloc(&small_uav, 64 << 10, 64 << 10, true, || {
            Some((4 << 10, SMALL_ALIGN))
        });
        assert_eq!(on, (4 << 10, SMALL_ALIGN, SMALL_ALIGN, 60 << 10));

        // Device refusal (returns 64 KiB alignment or non-smaller size) falls back cleanly.
        let refused_align = choose_pool_texture_alloc(&small_uav, 64 << 10, 64 << 10, true, || {
            Some((4 << 10, PAGE as u64))
        });
        assert_eq!(refused_align, (64 << 10, PAGE as u64, 0, 0));
        let refused_size = choose_pool_texture_alloc(&small_uav, 64 << 10, 64 << 10, true, || {
            Some((64 << 10, SMALL_ALIGN))
        });
        assert_eq!(refused_size, (64 << 10, PAGE as u64, 0, 0));

        // `same()` matches caller's Alignment=0 against stored Alignment=4096.
        let stored_4k = D3D12_RESOURCE_DESC { Alignment: SMALL_ALIGN, ..small_uav };
        assert!(same(&stored_4k, &small_uav));

        // Sixteen disjoint 4 KiB textures pack into one 64 KiB heap instead of 1 MiB.
        let n = 16usize;
        let items_4k: Vec<PackItem> = (0..n)
            .map(|i| PackItem {
                address: 0x1000_0000 + i * 0x1000,
                size: SMALL_ALIGN,
                alignment: SMALL_ALIGN,
                heap: 0,
            })
            .collect();
        let shares = ShareBits::new(n);
        let (offsets, placed) = pack_members(&items_4k, &shares, 1);
        for (i, &off) in offsets.iter().enumerate() {
            assert_eq!(off % SMALL_ALIGN, 0, "item {i} offset {off:#x} must be 4 KiB aligned");
        }
        assert_eq!(rounded_heap_size(&items_4k, &placed[0]), PAGE as u64);

        let multi = pack_members_multi(&items_4k, &shares, &vec![(0, 0); n], 1);
        assert_eq!(multi.best_bytes, PAGE as u64);
    }
}

#[cfg(test)]
mod page_share_bits_tests {
    use super::{SHARE_WORD_BITS, page_share_bits};

    fn shares(bits: &[u64], words_per_row: usize, i: usize, j: usize) -> bool {
        bits[i * words_per_row + j / SHARE_WORD_BITS] & (1u64 << (j % SHARE_WORD_BITS)) != 0
    }

    #[test]
    fn matches_the_direct_pairwise_page_relation_across_word_boundaries() {
        let members: usize = 130;
        let groups = vec![
            vec![64, 1, 63, 64],
            vec![1, 2, 65],
            vec![64, 65, 129],
            vec![],
            vec![3],
        ];
        let words_per_row = members.div_ceil(SHARE_WORD_BITS);
        let actual = page_share_bits(members, groups.iter().map(Vec::as_slice));
        let mut expected = vec![vec![false; members]; members];
        for group in &groups {
            for &i in group {
                for &j in group {
                    expected[i][j] = i != j;
                }
            }
        }
        for i in 0..members {
            for j in 0..members {
                assert_eq!(shares(&actual, words_per_row, i, j), expected[i][j], "pair ({i}, {j})");
            }
        }
    }

    #[test]
    fn relation_is_symmetric_but_not_transitive() {
        let groups = vec![vec![0, 1], vec![1, 2]];
        let bits = page_share_bits(3, groups.iter().map(Vec::as_slice));
        assert!(shares(&bits, 1, 0, 1));
        assert!(shares(&bits, 1, 1, 0));
        assert!(shares(&bits, 1, 1, 2));
        assert!(shares(&bits, 1, 2, 1));
        assert!(!shares(&bits, 1, 0, 2));
        assert!(!shares(&bits, 1, 2, 0));
        assert!(!shares(&bits, 1, 1, 1));
    }

    #[test]
    fn handles_empty_member_and_page_sets() {
        let no_groups: Vec<Vec<usize>> = Vec::new();
        assert!(page_share_bits(0, no_groups.iter().map(Vec::as_slice)).is_empty());
        assert_eq!(
            page_share_bits(3, std::iter::empty::<&[usize]>()),
            vec![0; 3],
        );
    }
}

#[cfg(test)]
mod page_share_bits_bench {
    use super::{SHARE_WORD_BITS, page_share_bits};

    /// Benchmark the old byte-per-pair matrix against the row bitset.
    /// Run with `cargo test --release -p xiaohu-gpu --lib page_share_bits_bench::bench_page_share_bits_vs_bool_matrix -- --ignored --nocapture`.
    #[test]
    #[ignore = "manual performance benchmark"]
    fn bench_page_share_bits_vs_bool_matrix() {
        use std::hint::black_box;
        use std::time::Instant;

        for members in [530usize, 4096usize] {
            let group_count = (members - 8).div_ceil(4) + 1;
            let groups: Vec<Vec<usize>> = (0..group_count)
                .map(|group| {
                    let start = group * 4;
                    (start..(start + 8).min(members)).collect()
                })
                .collect();
            let iterations = 100;

            let started = Instant::now();
            for _ in 0..iterations {
                let mut matrix = vec![vec![false; members]; members];
                for group in &groups {
                    for &i in group {
                        for &j in group {
                            matrix[i][j] = i != j;
                        }
                    }
                }
                black_box(matrix);
            }
            let bool_elapsed = started.elapsed();

            let started = Instant::now();
            for _ in 0..iterations {
                black_box(page_share_bits(members, groups.iter().map(Vec::as_slice)));
            }
            let bit_elapsed = started.elapsed();
            let bool_bytes = members * members * std::mem::size_of::<bool>();
            let bit_bytes =
                members * members.div_ceil(SHARE_WORD_BITS) * std::mem::size_of::<u64>();
            eprintln!(
                "members={members}, groups={}, stride=4, max_group=8, iterations={iterations}: bool={bool_elapsed:?} ({bool_bytes} bytes), bitset={bit_elapsed:?} ({bit_bytes} bytes), speedup={:.2}x",
                groups.len(),
                bool_elapsed.as_secs_f64() / bit_elapsed.as_secs_f64(),
            );
        }
    }

    #[test]
    fn incompatible_hdr_float_pair_isolates_cross_format_mismatches_only() {
        use super::{D3D12_RESOURCE_DESC, is_incompatible_hdr_float_pair};
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAGS,
        };
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R16G16B16A16_FLOAT,
            DXGI_FORMAT_R32G32B32A32_FLOAT, DXGI_FORMAT_R8G8B8A8_UNORM,
        };
        let tex = |format, flags| D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Format: format,
            Flags: flags,
            ..Default::default()
        };
        let rt_uav = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let hdr16 = tex(DXGI_FORMAT_R16G16B16A16_FLOAT, rt_uav);
        let hdr11 = tex(DXGI_FORMAT_R11G11B10_FLOAT, rt_uav);
        let hdr32 = tex(DXGI_FORMAT_R32G32B32A32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let unorm = tex(DXGI_FORMAT_R8G8B8A8_UNORM, rt_uav);
        let ro = tex(DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAGS(0));

        assert!(is_incompatible_hdr_float_pair(&hdr16, &hdr11, 8, 4, 4));
        assert!(is_incompatible_hdr_float_pair(&hdr32, &hdr16, 8, 4, 4));
        assert!(is_incompatible_hdr_float_pair(&hdr32, &hdr11, 8, 8, 4));
        // Full identical footprint or same format remains compatible.
        assert!(!is_incompatible_hdr_float_pair(&hdr16, &hdr11, 8, 8, 8));
        assert!(!is_incompatible_hdr_float_pair(&hdr16, &hdr16, 8, 4, 4));
        // Non-HDR or read-only textures are untouched.
        assert!(!is_incompatible_hdr_float_pair(&hdr16, &unorm, 8, 4, 4));
        assert!(!is_incompatible_hdr_float_pair(&hdr16, &ro, 8, 4, 4));
    }

    #[test]
    fn isolate_tiled_hdr_conflicts_prevents_cascading_detachments_and_clears_shares() {
        use super::{ShareBits, isolate_tiled_hdr_conflicts};
        // B (0, 8 MiB) conflicts with C (1, 4 MiB) and with A (2, 16 MiB).
        // C compatibly shares pages with D (3, 4 MiB).
        // Descending smaller-size order resolves (0, 2) first, detaching B once
        // without cascading detachment onto C.
        let sizes = [8 << 20, 4 << 20, 16 << 20, 4 << 20];
        let mut conflicts = [(0, 1), (0, 2)];
        let mut pages_of = vec![
            vec![[0, 0], [0, 1]],
            vec![[0, 0]],
            vec![[0, 0], [0, 1], [0, 2], [0, 3]],
            vec![[0, 0]],
        ];
        let mut shares = ShareBits::new(4);
        for i in 0..4 {
            for j in (i + 1)..4 {
                shares.set_pair(i, j);
            }
        }
        let isolated = isolate_tiled_hdr_conflicts(&sizes, &mut conflicts, &mut pages_of, &mut shares);
        assert_eq!(isolated, 1);
        assert!(pages_of[0].is_empty(), "intermediate B must be detached");
        assert!(!pages_of[1].is_empty(), "smaller C must not suffer cascading detachment");
        assert!(!pages_of[2].is_empty(), "largest A stays shared");
        assert!(!pages_of[3].is_empty(), "compatible D stays shared");
        for k in 0..4 {
            assert!(!shares.get(0, k) && !shares.get(k, 0), "detached B row/col must be cleared");
        }
        assert!(shares.get(1, 3) && shares.get(3, 1), "compatible C/D pair remains shared");
    }

    #[test]
    fn hdr_isolate_switch_keeps_default_off_and_avoids_cascading_neighbors() {
        use super::{D3D12_RESOURCE_DESC, HashMap, SharePolicy, compute_share_matrix_with_layouts_hdr};
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        };
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R16G16B16A16_FLOAT,
        };
        let rt_uav = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let tex = |format| D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Format: format,
            Flags: rt_uav,
            ..Default::default()
        };
        // 0: large RGBA16F (4 pages), 1: small R11G11B10F (2 pages), 2: small R11G11B10F (2 pages)
        let descs = [
            tex(DXGI_FORMAT_R16G16B16A16_FLOAT),
            tex(DXGI_FORMAT_R11G11B10_FLOAT),
            tex(DXGI_FORMAT_R11G11B10_FLOAT),
        ];
        let layouts = [crate::barriers::LAYOUT_UNDEFINED; 3];
        let mut by_page: HashMap<[usize; 2], Vec<usize>> = HashMap::new();
        by_page.insert([0, 0], vec![0, 1, 2]);
        by_page.insert([0, 1], vec![0, 1, 2]);
        by_page.insert([0, 2], vec![0]);
        by_page.insert([0, 3], vec![0]);

        let off = compute_share_matrix_with_layouts_hdr(&descs, &layouts, &by_page, SharePolicy::StrictAll, false);
        assert!(off.shares.get(0, 1));
        assert!(off.shares.get(1, 2));
        assert_eq!(off.narrow_stats.hdr_isolated_pairs, 0);

        let on = compute_share_matrix_with_layouts_hdr(&descs, &layouts, &by_page, SharePolicy::StrictAll, true);
        assert!(!on.shares.get(0, 1), "cross-format mismatched HDR pair (0,1) must be isolated");
        assert!(!on.shares.get(0, 2), "cross-format mismatched HDR pair (0,2) must be isolated");
        assert!(on.shares.get(1, 2), "compatible same-format HDR pair (1,2) must stay shared");
        assert_eq!(on.narrow_stats.hdr_isolated_pairs, 2);
        assert_eq!(on.narrow_stats.hdr_preserved_pairs, 1);
    }
}
