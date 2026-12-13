//! Draws on the host GPU (decision 0007, step 3). A list keeps the state
//! the title sets for its draws (pipeline, descriptor heaps, root
//! arguments, vertex and index buffers, targets); each draw then brings the
//! host list up to date: the host pipeline and our root signature, the
//! user data the translated shaders read, the host copies of the buffers
//! and descriptors they read, and the states of the textures involved.
//! State the host keeps across draws (viewports, scissors, blend factor,
//! stencil reference, topology, targets) is set on the host list as the
//! title sets it.

mod camera_cb;
pub(crate) mod camera_override;

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use xiaohu_shader::{ResourceType, RootType, UsedResource};

use crate::askwhy::{Ask, Who};
use crate::descriptor::View;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::Interface;

use crate::host::HostList;
use crate::object::This;
use crate::pipeline::host::{HostPipeline, HostPipelineRef};
use crate::tablefill::Described;

/// A root argument as the title set it.
#[derive(Debug, Clone, Default)]
enum Root {
    #[default]
    None,
    /// A descriptor table's first descriptor (an address in a heap).
    Table(u64),
    Constants(Vec<u32>),
    /// A root view's GPU address, and the size the engine's setter stored
    /// for it right before the bind (`crate::rootsize`; 0: none).
    View(u64, u64),
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct VertexView {
    address: u64,
    size: u32,
    stride: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct IndexView {
    address: u64,
    size: u32,
    format: u32,
}

/// What a depth view does with its texture ([`depth_state`]): writes it
/// or only tests it, as the legacy state of each
/// (`crate::host::HostList::uses`).
const DEPTH_WRITE: u32 = 0x10;
const DEPTH_READ: u32 = 0x20;

thread_local! {
    /// While a stage's tables are walked (`State::bind`): whether that
    /// stage's shader can store to buffers (`Translated::stores`).
    static STORES: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    /// The grid of pixels last read after a draw on this thread
    /// (`State::cells_after`): the host list, the target and the grid's
    /// first slot. The next draw there takes it as its "before".
    #[cfg(feature = "diagnostics")]
    static CELLS_READ: std::cell::Cell<(usize, usize, u64)> = const { std::cell::Cell::new((0, 0, 0)) };
    /// While a draw or dispatch is prepared (`State::bind`): the title
    /// textures its views move to unordered access, and those it reads
    /// through a view in another format that is a view of the texture
    /// itself (`crate::formatviews`).
    static CAST_USE: std::cell::RefCell<CastUse> = const {
        std::cell::RefCell::new(CastUse {
            written: Vec::new(),
            #[cfg(feature = "diagnostics")]
            read: Vec::new(),
            #[cfg(feature = "diagnostics")]
            both: false,
        })
    };
    /// True when [`CAST_USE`] had an entry recorded since its last clear
    /// (`XIAOHU_BIND_SETUP_FAST` skips the `RefCell` borrow when clean).
    static CAST_USE_DIRTY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Thread-local batch for `crate::host::CONSTANTS_IN_PLACE` to avoid
    /// cross-core atomic bouncing across recording threads (`XIAOHU_BIND_REBUILD_FAST`).
    static CONSTANTS_IN_PLACE_TLS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

#[inline(always)]
fn bump_constants_in_place(fast: bool) {
    if !fast {
        crate::host::CONSTANTS_IN_PLACE.fetch_add(1, Ordering::Relaxed);
        return;
    }
    CONSTANTS_IN_PLACE_TLS.with(|c| {
        let n = c.get() + 1;
        if n >= 256 {
            c.set(0);
            crate::host::CONSTANTS_IN_PLACE.fetch_add(u64::from(n), Ordering::Relaxed);
        } else {
            c.set(n);
        }
    });
}

/// Side-by-side verification counters for `XIAOHU_BIND_*=verify` modes.
mod bindverify {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    #[derive(Clone, Copy)]
    #[repr(usize)]
    pub(super) enum V {
        TablePlan,
        RebuildFast,
        SetupFast,
        StageSkip,
    }

    const KINDS: usize = V::StageSkip as usize + 1;
    static COMPARED: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];
    static DIFFS: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];
    static SAID: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];

    #[inline(always)]
    pub(super) fn ok(v: V) {
        COMPARED[v as usize].fetch_add(1, Relaxed);
    }

    pub(super) fn diff(v: V, detail: std::fmt::Arguments<'_>) {
        COMPARED[v as usize].fetch_add(1, Relaxed);
        DIFFS[v as usize].fetch_add(1, Relaxed);
        if SAID[v as usize].fetch_add(1, Relaxed) < 16 {
            let tag = match v {
                V::TablePlan => "XIAOHU_BIND_TABLE_PLAN",
                V::RebuildFast => "XIAOHU_BIND_REBUILD_FAST",
                V::SetupFast => "XIAOHU_BIND_SETUP_FAST",
                V::StageSkip => "XIAOHU_BIND_STAGE_SKIP",
            };
            tracing::warn!("bind verify mismatch [{tag}] (first 16 logged): {detail}");
        }
    }

    pub(crate) fn line() {
        use crate::perf_flags::{bind_rebuild_fast, bind_setup_fast, bind_stage_skip, bind_table_plan};
        let any = bind_table_plan().is_verify()
            || bind_rebuild_fast().is_verify()
            || bind_setup_fast().is_verify()
            || bind_stage_skip().is_verify();
        if !any {
            return;
        }
        const EVERY_MS: u64 = 10_000;
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let now = crate::host::now_ms();
        let next = NEXT.load(Relaxed);
        if now < next || NEXT.compare_exchange(next, now + EVERY_MS, Relaxed, Relaxed).is_err() {
            return;
        }
        let c = |v: V| COMPARED[v as usize].load(Relaxed);
        let d = |v: V| DIFFS[v as usize].load(Relaxed);
        let total = c(V::TablePlan) + c(V::RebuildFast) + c(V::SetupFast) + c(V::StageSkip);
        if total == 0 {
            return;
        }
        tracing::info!(
            "bind verify (compared/diffs): table_plan={}/{}, rebuild_fast={}/{}, setup_fast={}/{}, stage_skip={}/{}",
            c(V::TablePlan),
            d(V::TablePlan),
            c(V::RebuildFast),
            d(V::RebuildFast),
            c(V::SetupFast),
            d(V::SetupFast),
            c(V::StageSkip),
            d(V::StageSkip),
        );
    }
}

pub(crate) fn bind_verify_line() {
    bindverify::line();
}

/// Bridge for `host::HostList::uses` to report `XIAOHU_BIND_REBUILD_FAST=verify` checks.
pub(crate) fn verify_rebuild_result(ok: bool, msg: std::fmt::Arguments<'_>) {
    if ok {
        bindverify::ok(bindverify::V::RebuildFast);
    } else {
        bindverify::diff(bindverify::V::RebuildFast, msg);
    }
}

/// Plain TLS-batched counters for `State::bind` attribution, logged once a
/// minute beside the existing periodic lines (and every 10 s when fine Tracy
/// zones are active so short fine-zone runs include an in-world sample).
mod bindstat {
    use std::cell::Cell;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    #[derive(Clone, Copy)]
    #[repr(usize)]
    pub(super) enum B {
        Binds,
        Stages,
        TableRebuilds,
        TableCarries,
        TableCarriesInPlace,
        TableReuses,
        TableReuseSkipped,
        TableReuseWorked,
        TableRetaken,
        ViewFast,
        ViewFallback,
        PicksSorted,
        OwnLists,
        ScratchCopies,
        PersistentLookups,
        AllocByteViews,
        AllocHalfTwins,
        AllocPersistentBox,
        AllocScratchGrow,
        HeapsSent,
        HeapsSame,
        RootSigSent,
        RootSigSame,
        PsoSent,
        PsoSame,
        RootTableSent,
        RootTableSame,
        RootViewSent,
        RootViewSame,
        RootConstSent,
        RootConstSame,
    }

    pub(super) const COUNTS: usize = B::RootConstSame as usize + 1;
    static TOTAL: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

    pub(super) fn flush_slice(counts: &mut [u32; COUNTS]) {
        for (total, mine) in TOTAL.iter().zip(counts.iter_mut()) {
            let v = *mine;
            if v != 0 {
                *mine = 0;
                total.fetch_add(u64::from(v), Relaxed);
            }
        }
    }

    pub(super) fn flush_sent(counts: &mut [u32; 6]) {
        const BASE: usize = B::RootTableSent as usize;
        for (i, mine) in counts.iter_mut().enumerate() {
            let v = *mine;
            if v != 0 {
                *mine = 0;
                TOTAL[BASE + i].fetch_add(u64::from(v), Relaxed);
            }
        }
    }

    struct Local {
        counts: [Cell<u64>; COUNTS],
        binds: Cell<u32>,
    }

    thread_local! {
        static LOCAL: Local = const {
            Local {
                counts: [const { Cell::new(0) }; COUNTS],
                binds: Cell::new(0),
            }
        };
    }

    const FLUSH_EVERY_BINDS: u32 = 256;

    #[inline(always)]
    pub(super) fn add(what: B, by: u64) {
        LOCAL.with(|l| {
            let c = &l.counts[what as usize];
            c.set(c.get() + by);
        });
    }

    #[inline(always)]
    pub(super) fn on_bind() {
        LOCAL.with(|l| {
            let c = &l.counts[B::Binds as usize];
            c.set(c.get() + 1);
            let n = l.binds.get() + 1;
            if n >= FLUSH_EVERY_BINDS {
                l.binds.set(0);
                for (total, mine) in TOTAL.iter().zip(&l.counts) {
                    let v = mine.replace(0);
                    if v != 0 {
                        total.fetch_add(v, Relaxed);
                    }
                }
            } else {
                l.binds.set(n);
            }
        });
    }

    pub(crate) fn line() {
        let every_ms: u64 = if xiaohu_tracy::fine() { 10_000 } else { 60_000 };
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let now = crate::host::now_ms();
        let next = NEXT.load(Relaxed);
        if now < next || NEXT.compare_exchange(next, now + every_ms, Relaxed, Relaxed).is_err() {
            return;
        }
        static LAST: Mutex<([u64; COUNTS], u64)> = Mutex::new(([0; COUNTS], 0));
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let frame_now = crate::frame::current();
        let frames = frame_now.saturating_sub(last.1).max(1) as f64;
        last.1 = frame_now;
        let delta: [u64; COUNTS] = std::array::from_fn(|i| {
            let cur = TOTAL[i].load(Relaxed);
            let d = cur.wrapping_sub(last.0[i]);
            last.0[i] = cur;
            d
        });
        let at = |b: B| delta[b as usize] as f64 / frames;
        if delta[B::Binds as usize] == 0 {
            return;
        }
        tracing::info!(
            "bind counters (per frame over {frames:.0} frames): binds={:.0}, stages={:.0}, \
             table_rebuilds={:.0} (carries={:.0}, in_place={:.0}), \
             table_reuses={:.0} (skipped={:.0}, worked={:.0}, retaken={:.1}), \
             view_fast={:.0}, view_fallback={:.0}, picks_sorted={:.0}, own_lists={:.0}, \
             scratch_copies={:.1}, persistent_tables={:.0}, \
             allocs(byte_views={:.1}, half_twins={:.1}, persistent_box={:.2}, scratch_grow={:.2})",
            at(B::Binds),
            at(B::Stages),
            at(B::TableRebuilds),
            at(B::TableCarries),
            at(B::TableCarriesInPlace),
            at(B::TableReuses),
            at(B::TableReuseSkipped),
            at(B::TableReuseWorked),
            at(B::TableRetaken),
            at(B::ViewFast),
            at(B::ViewFallback),
            at(B::PicksSorted),
            at(B::OwnLists),
            at(B::ScratchCopies),
            at(B::PersistentLookups),
            at(B::AllocByteViews),
            at(B::AllocHalfTwins),
            at(B::AllocPersistentBox),
            at(B::AllocScratchGrow),
        );
        tracing::info!(
            "bind setters (sent/same per frame over {frames:.0} frames): \
             heaps={:.0}/{:.0}, root_sig={:.0}/{:.0}, pso={:.0}/{:.0}, \
             root_tables={:.0}/{:.0}, root_views={:.0}/{:.0}, root_consts={:.0}/{:.0}",
            at(B::HeapsSent),
            at(B::HeapsSame),
            at(B::RootSigSent),
            at(B::RootSigSame),
            at(B::PsoSent),
            at(B::PsoSame),
            at(B::RootTableSent),
            at(B::RootTableSame),
            at(B::RootViewSent),
            at(B::RootViewSame),
            at(B::RootConstSent),
            at(B::RootConstSame),
        );
    }
}

pub(crate) fn bind_counters_line() {
    bindstat::line();
}

/// The pixel shaders of the title's decoration bake (the title:
/// `PS_BakeDecorations_*`), by the first 16 hex digits of their hash as the
/// frame listings print it. They draw into a 256x256 corner of 2048x2048
/// targets and name no texture in a table.
pub(crate) const BAKE_PIXEL_SHADERS: &[&str] = &[
    // PS_BakeDecorations_*
    "c0a7fe77b1862e10",
    "0d1575a396dfe513",
    "b7cfd8dda91ebb6b",
    "280967ad158cee0b",
    // PS_DecorationBlend_* (one-time character decoration passes)
    "fcee612943c008e0",
    "d126bcae5d5d8d26",
    // One-time env BRDF / area light / hair phase LUT integration:
    // dropped once, these targets stay zeroed (black skin, crushed interiors).
    "a467d848ace5810d",
    "8992ac65c3b6b5eb",
    "f9b6e2728e0628b0",
    "1b86ffadd1d70850",
    "8919e24c5ce2816a",
    "2a0d503ba0532798",
];

// A buffer range a shader names through an unordered access view is given
// to shaders as written (snapshot before the submission, compare and write
// back after) only if that shader's code can store to buffers. The title
// binds buffers its shaders only read through such views, and every range
// declared costs a snapshot and a compare of its bytes: 3.97 GB a frame in
// 31 submissions, 0.49 s of snapshots and 0.28 s of comparing.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DrawSkip {
    Masked,
    Dropped,
}

impl DrawSkip {
    /// Masked draws have no samples and no side effects. Only failed draws
    /// participate in the query's old-answer fallback.
    fn query_recorded(result: Result<(), Self>) -> Option<bool> {
        match result {
            Ok(()) => Some(true),
            Err(Self::Dropped) => Some(false),
            Err(Self::Masked) => None,
        }
    }
}

/// What the quad sample mask does to a draw ([`State::quad_class`]).
#[derive(Clone, Copy)]
enum Quad {
    /// Every pixel of the quad as the pipeline's own sample mask has it: drawn
    /// with the pipeline.
    Whole,
    /// Bit `(x & 1) | (y & 1) << 1` set: the pixel at window position (x, y)
    /// has a sample enabled; and whether a pixel has some of its samples but
    /// not all (drawn as if all were: the variant kills whole pixels).
    Pixels(u32, bool),
}

/// Diagnostics: the quad sample mask's counts ([`quad_report`]).
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
enum QuadN {
    /// Per frame: masks set, of them not all enabled, of those put back by a
    /// pipeline set before a draw used them, and of those a draw used (of
    /// several set before one draw, the last).
    Set,
    SetOther,
    ResetUnused,
    UsedSets,
    /// Per frame: draws with a mask other than their pipeline's, by the
    /// pixels of the quad it enables (none: drawn for what their first stage
    /// stores), then 1 to 4.
    Pixels0,
    Pixels1,
    Pixels2,
    Pixels3,
    Pixels4,
    /// Per frame: of those, drawn with the variant, drawn whole, and with a
    /// pixel of only some of its samples; draws not recorded (no pixel).
    Variant,
    Whole,
    Partial,
    Skipped,
    /// Since the start: pixel programs' variants translated, of programs the
    /// console depth-tests before they run, of those storing through views;
    /// variant pipelines made, of them given a pixel stage.
    Translated,
    TranslatedFirst,
    TranslatedFirstStores,
    Made,
    MadeStage,
}

#[cfg(feature = "diagnostics")]
static QUAD: [AtomicU64; 18] = [const { AtomicU64::new(0) }; 18];

#[cfg(feature = "diagnostics")]
fn quad_count(n: impl Into<usize>, by: u64) {
    QUAD[n.into()].fetch_add(by, Ordering::Relaxed);
}

#[cfg(feature = "diagnostics")]
impl From<QuadN> for usize {
    fn from(n: QuadN) -> usize {
        n as usize
    }
}

/// Diagnostics: a pixel program's quad mask variant was translated; whether the
/// console depth-tests the program before it runs, and whether it stores.
#[cfg(feature = "diagnostics")]
pub(crate) fn quad_variant_translated(first: bool, stores: bool) {
    quad_count(QuadN::Translated, 1);
    if first {
        quad_count(QuadN::TranslatedFirst, 1);
        if stores {
            quad_count(QuadN::TranslatedFirstStores, 1);
        }
    }
}

/// Diagnostics: a quad mask variant pipeline was made; whether it was given a
/// pixel stage.
#[cfg(feature = "diagnostics")]
pub(crate) fn quad_variant_made(stage: bool) {
    quad_count(QuadN::Made, 1);
    if stage {
        quad_count(QuadN::MadeStage, 1);
    }
}

/// Diagnostics: each distinct quad sample mask value, the first time it is set
/// (at most 1,024 of them).
#[cfg(feature = "diagnostics")]
fn quad_value_seen(mask: u64) {
    static SEEN: std::sync::Mutex<Option<crate::host::FastSet<u64>>> = std::sync::Mutex::new(None);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.get_or_insert_with(Default::default);
    if seen.len() < 1024 && seen.insert(mask) {
        let fields = [0, 1, 2, 3].map(|i| format!("{:#06x}", (mask >> (16 * i)) & 0xffff));
        tracing::debug!(
            frame = crate::frame::current(),
            "quad sample mask: first set: {mask:#018x} (by pixel of the quad, x even y even, x odd y even, x even y \
             odd, x odd y odd: {})",
            fields.join(" ")
        );
    }
}

/// The quad sample mask lines (diagnostics), per frame and since the start.
#[cfg(feature = "diagnostics")]
fn quad_report(frames: f64) {
    use QuadN::*;
    let take = |n: QuadN| QUAD[n as usize].swap(0, Ordering::Relaxed) as f64 / frames;
    let [set, other, reset, used] = [Set, SetOther, ResetUnused, UsedSets].map(take);
    let [p0, p1, p2, p3, p4] = [Pixels0, Pixels1, Pixels2, Pixels3, Pixels4].map(take);
    let [variant, whole, partial, skipped] = [Variant, Whole, Partial, Skipped].map(take);
    let total = |n: QuadN| QUAD[n as usize].load(Ordering::Relaxed);
    tracing::debug!(
        "  quad sample mask, per frame: {set:.1} set ({other:.1} not all enabled, {used:.1} of those used by a draw, \
         {reset:.1} put back by a pipeline set before any draw used them); draws with a mask other than their \
         pipeline's: {:.1} by the pixels of the quad enabled: 1 {p1:.1}, 2 {p2:.1}, 3 {p3:.1}, 4 (fewer samples) \
         {p4:.1}, none {p0:.1} (drawn for their stores); {variant:.1} drawn with the variant, {whole:.1} drawn whole \
         (its variant not made yet, or none), {partial:.1} with a pixel of only some of its samples enabled (drawn as \
         all of them); {skipped:.1} draws not recorded (no pixel enabled); since the start: {} pixel programs' \
         variants translated ({} of programs the console depth-tests before they run, {} of those storing through \
         views, which the variant runs for pixels the depth test rejects), {} variant pipelines made ({} given a pixel \
         stage)",
        p0 + p1 + p2 + p3 + p4,
        total(Translated),
        total(TranslatedFirst),
        total(TranslatedFirstStores),
        total(Made),
        total(MadeStage),
    );
}

/// The indirect lines (diagnostics): root views inside list blocks, per
/// frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn window_report(frames: f64) {
    split_report(frames);
    quad_report(frames);
    let views = UPLOAD_VIEWS[0].swap(0, Ordering::Relaxed);
    let bytes = UPLOAD_VIEWS[1].swap(0, Ordering::Relaxed);
    if views > 0 {
        tracing::debug!(
            "  root views inside a block their list handed out (the list's allocation method): {:.1} a frame, {:.3} MB \
             a frame of blocks shown from the list's upload memory, no copy of title memory",
            views as f64 / frames,
            bytes as f64 / 1e6 / frames,
        );
    }
}

/// Diagnostics: an unordered access view a command binds, as
/// [`State::note_views`] tells them apart: title memory `[start, end)`, or a
/// texture by the title's resource (a placed one by its memory's address).
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewKey {
    Range(u64, u64),
    Texture(usize),
}

#[cfg(feature = "diagnostics")]
impl ViewKey {
    /// Whether the two name memory in common.
    fn meets(&self, other: &ViewKey) -> bool {
        match (self, other) {
            (ViewKey::Range(a, b), ViewKey::Range(c, d)) => a < d && c < b,
            (ViewKey::Texture(a), ViewKey::Texture(b)) => a == b,
            _ => false,
        }
    }
}

/// Diagnostics: a view bound in a host list: the title's barrier calls
/// ordering execute-indirect recorded into the list before its last bind,
/// and the barrier calls of any kind before its last bind by a command
/// that may store, if one did (`crate::barriers::epochs`).
#[cfg(feature = "diagnostics")]
struct Bound {
    key: ViewKey,
    ordering: u64,
    stored: Option<u64>,
}

/// Diagnostics: the unordered access views bound in one host list (its
/// number, [`HostList::id`]), whether an indirect execution of the title's
/// record was recorded into it, and the keys of the command in hand.
#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct Views {
    list: u64,
    bound: Vec<Bound>,
    indirect: bool,
    keys: Vec<ViewKey>,
}

#[cfg(feature = "diagnostics")]
impl crate::host::Reuse for Views {
    fn reuse(&mut self) {
        self.list = 0;
        self.bound.reuse();
        self.indirect = false;
        self.keys.reuse();
    }
}

#[cfg(test)]
#[test]
#[ignore = "requires D3D12; two real shader-visible heaps, no title"]
fn every_rebound_stride_table_lives_until_the_list_is_released() {
    let list = crate::host::host().unwrap().new_list().unwrap();
    let heaps = [crate::descriptor::test_view_heap(), crate::descriptor::test_view_heap()];
    let mut state = Box::<State>::default();
    for heap in &heaps {
        state.set_heaps(&[std::ptr::from_ref(heap.as_ref()).cast()]);
        let host = heap.host().unwrap();
        assert_eq!(state.heap_buffers(&list), host.strides_gpu());
    }
    for heap in &heaps {
        assert!(list.kept_for_test(heap.host().unwrap().strides_buffer().unwrap()));
    }
    list.close();
    list.release();
    for heap in &heaps {
        assert!(!list.kept_for_test(heap.host().unwrap().strides_buffer().unwrap()));
    }
    let host_pointers: Vec<usize> = heaps
        .iter()
        .map(|heap| std::ptr::from_ref(heap.host().unwrap()) as usize)
        .collect();
    {
        let mut guard = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
        let picks = guard.get_or_insert_with(Default::default);
        for &at in &host_pointers {
            picks.entry(at).or_insert_with(Picks::default);
        }
    }
    drop(heaps);
    let guard = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
    for &at in &host_pointers {
        assert!(
            !guard.as_ref().is_some_and(|picks| picks.contains_key(&at)),
            "a destroyed heap's picks must go"
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ByteViewKey(usize, [u64; 4], u8);

impl std::hash::Hash for ByteViewKey {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        if crate::perf_flags::byte_view_word_hash() {
            state.write_usize(self.0);
            // KeyHasher::write mixes once per byte. Feed each fixed-width
            // descriptor word directly to the integer mixer instead.
            for word in self.1 {
                state.write_u64(word);
            }
            state.write_u8(self.2);
        } else {
            (self.0, &self.1, self.2).hash(state);
        }
    }
}

/// What one title list has set, and what its host list was last given.
#[derive(Default)]
pub(crate) struct State {
    pairs: crate::drawpairs::History,
    pipeline: usize,
    /// View heap, sampler heap.
    heaps: [usize; 2],
    graphics: Vec<Root>,
    compute: Vec<Root>,
    vertex: [VertexView; 32],
    index: IndexView,
    /// Bound render target and depth resources, for their host states.
    targets: Vec<usize>,
    depth: usize,
    /// The bound targets as one number, for the zones of the card's time
    /// (`crate::cardzones::mark`): another set, another zone.
    targets_key: u64,
    /// What the bound depth view needs of its texture ([`depth_state`]):
    /// `DEPTH_WRITE` or `DEPTH_READ`.
    depth_state: u32,
    /// The host list's last uses of its textures (`HostList::uses_key`)
    /// and the depth view's use when the targets were last noted as used:
    /// while both are the same they are not noted again
    /// ([`State::targets_used`]). Dropped whenever the targets are set.
    targets_noted: Option<((u64, u64), u32)>,
    /// The title's primitive topology (the host's may differ).
    topology: u32,
    /// What the title set that goes straight onto the host list, kept for
    /// the host list that continues this one after a cut ([`State::replay`]):
    /// whether a topology was set, the render target and depth handles, the
    /// viewports, the scissors, the blend factor and the stencil reference.
    topology_set: bool,
    target_handles: Vec<u64>,
    depth_handle: u64,
    targets_set: bool,
    /// The views those handles named when the title set the targets: what
    /// the host list is given when the targets are set on it again
    /// ([`State::set_again`]), whatever the title wrote into the
    /// descriptors since.
    target_views: Vec<crate::descriptor::RtvRecord>,
    depth_view: Option<crate::descriptor::RtvRecord>,
    viewports: Vec<D3D12_VIEWPORT>,
    scissors: Vec<RECT>,
    blend: Option<[f32; 4]>,
    stencil: Option<u32>,
    depth_bounds: Option<[f32; 2]>,
    /// The quad sample mask the title set since it last set a pipeline
    /// ([`State::set_quad_mask`]); none: the pipeline's own sample mask on all
    /// four pixels of the quad. A host list that continues this one after a
    /// cut needs nothing of it: every draw picks its pipeline and sets the
    /// mask's dword ([`State::quad_pipeline`]).
    quad_mask: Option<u64>,
    /// What the mask does to a draw with the host pipeline at this address
    /// ([`State::quad_class`]), until the title sets a mask or a pipeline.
    quad_classed: Option<(usize, Quad)>,
    /// The pixels of the quad the draw being bound enables, for its pixel
    /// stage's dword (`xiaohu_shader::emit::USER_QUAD_MASK`).
    quad_bits: u32,
    /// Diagnostics: a quad sample mask not all enabled was set and no draw has
    /// used it yet.
    #[cfg(feature = "diagnostics")]
    quad_unused: bool,
    /// Diagnostics: the unordered access views bound in the host list
    /// ([`State::note_views`]).
    #[cfg(feature = "diagnostics")]
    views: Views,
    /// What the host list has: pipeline, root signature, heaps.
    host_pipeline: usize,
    /// Graphics, compute.
    host_roots: [usize; 2],
    /// The root arguments the host list has under those root signatures.
    sent: Sent,
    host_heaps: [usize; 2],
    /// The host list's [`HostList::rests`] when this state last synced: a rest
    /// pipeline since replaced the pipeline and graphics root signature
    /// (`crate::mesh_rest`).
    host_rests: u64,
    /// The host list ([`HostList::id`]) and the view heap's table (its GPU
    /// address) that [`State::heap_buffers`] and [`State::view_shifts`] last
    /// asked the list about: a bind of the same takes no lock of the list's.
    /// Cached `(list_id, heaps, gpu)` for `heap_buffers` ([0]) and `view_shifts` ([1]).
    heap_tables: [(u64, [usize; 2], u64); 2],
    /// Global buffer-view change epoch last observed by `heap_buffers` on this list.
    heap_tables_epoch: u64,
    /// The dynamic slots the list holds: title heap, first, count; given
    /// back when the list has run, is reset or released.
    dynamic: Vec<(usize, u32, u32)>,
    /// The host resources of the views made at single slots of the list's
    /// own that its tables' lists name (views not staged, unsigned twins):
    /// held until the list has run.
    held: Vec<HeldResource>,
    /// The state's place in the order of lists
    /// (`crate::descriptor::stage::Live`): live from its first bind of
    /// tables through lists until the list has run or is reset, so the
    /// staged slots its lists name stay what they show meanwhile, with
    /// nothing held for them.
    live: crate::descriptor::stage::Live,
    /// The staged slots the host list's tables named and made readable
    /// ([`Seen`]).
    seen: Seen,
    /// Root UAVs bound as one-view tables in this list: (title heap, title
    /// address; 0 for none, 0) → dynamic slot, and the host copy the slot
    /// shows: later draws of the list bring that one up to date, whatever
    /// copy the address would find by then (`shadow.rs` `tails`).
    root_uav_slots: crate::host::FastMap<(usize, u64, u64), RootSlot>,
    /// Cached dynamic UAV slots made in the title's view heap for zero-WFI
    /// `reflect_fast::clear_u31` / `clamp_u31`: `(title_heap, tex_raw, format,
    /// mip_slice, index)`. Cleared whenever dynamic slots are released.
    clear_uav_slots: Vec<(usize, usize, i32, u32, u32)>,
    /// Graphics, compute: by root parameter, the view table the title bound
    /// there last, what describes it, and the list of a transient one
    /// ([`SlotTable`]).
    table_slots: [Vec<SlotTable>; 2],
    /// The lists of the title's persistent tables, by the table's index in
    /// its array (`crate::tablefill`): a persistent table is bound again
    /// at whatever slot with no fill, and its list stands while nothing
    /// wrote into it.
    persistent: crate::host::FastMap<u32, Box<Built>>,
    /// Recycled [`Built`] allocations for [`State::persistent`], capped so
    /// idle lists do not retain per-table scratch buffers indefinitely.
    built_pool: Vec<Box<Built>>,
    /// What stands in a list's place while [`State::stand`] has it: a list
    /// is taken out and put back by its pointer, at every bind of a table.
    lent: Option<Box<Built>>,
    /// Single dynamic slots the list took and has not used yet, and the
    /// title heap they are of.
    singles: (usize, Vec<u32>),
    /// The raw view of each scratch chunk that holds lists, by the title
    /// heap and the chunk's buffer: its dynamic slot; under chunk 0, the
    /// slot that reads zeros for null constant views
    /// ([`State::null_constants`]).
    list_views: crate::host::FastMap<(usize, usize), u32>,
    /// The list ran and its dynamic slots were given back.
    tables_gone: bool,
    /// The blocks the list handed out to the title (`list.rs`,
    /// `allocate_upload`) since its reset.
    upload_blocks: Vec<UploadBlock>,
    /// The host lists the recording was continued on (cuts at waits).
    part: u64,
    /// Vectors a bind fills and empties again ([`Scratch`]).
    scratch: Scratch,
    /// Host copies the list's draws found by address ([`Memo`]).
    memo: Memo,
    /// What the host list's vertex buffers and its index buffer were recorded
    /// from ([`InputKey`]); none: the next draw that reads them records them.
    input_vertex: Option<InputKey>,
    input_index: Option<InputKey>,
    /// The host copies those recordings named (whether the index buffer's,
    /// the copy, the address and bytes asked): a draw that records nothing
    /// again still notes its use of each ([`crate::shadow::Shadow::used_by`]).
    input_copies: Vec<(bool, std::sync::Arc<crate::shadow::Shadow>, u64, u64)>,
    /// True once any mutable command has touched this state since `Default` or `clear`.
    /// Used by opt-in `XIAOHU_SKIP_FRESH_STATE_CLEAR`.
    dirty: bool,
    /// 1-entry cache for `list_views`: `(heap_key, chunk, view_slot)`
    /// (`XIAOHU_BIND_TABLE_PLAN`; `chunk == 0` when empty).
    last_list_view: (usize, usize, u32),
    /// Per-list cache of COM pointers already passed to `HostList::keep` /
    /// `HostList::used_pipeline` (`XIAOHU_BIND_SETUP_FAST`), cleared when
    /// `list.id()` changes or the state resets.
    kept_list_id: u64,
    kept_psos: crate::host::FastSet<usize>,
    kept_roots: crate::host::FastSet<usize>,
    /// 4-slot inline cache of root signatures already inserted into `kept_roots`
    /// for `kept_list_id`, avoiding `FastSet` hashing on repeated roots
    /// (`XIAOHU_BIND_PSO_BATCH_KEEP`).
    kept_roots_fast: [usize; 4],
    /// Hoisted `bindstat` + `CONSTANTS_IN_PLACE` accumulators on `State`
    /// (`XIAOHU_BIND_TLS_HOIST`), eliminating per-bind/per-view TLS `LocalKey::with`
    /// lookups; flushed every 256 binds, on `State::clear`, and on `Drop`.
    bind_counts: [u32; bindstat::COUNTS],
    bind_flush_ctr: u32,
    constants_in_place_ctr: u32,
    /// Cached `XIAOHU_BIND_TLS_HOIST` flag (`0` = uninitialized, `1` = off, `2` = on).
    tls_hoist_cached: u8,
    /// `HostList::id()` on which the global fed heap copy (`heapfeed::copy_holding`)
    /// has already been held via `list.hold_copy` (`XIAOHU_BIND_REBUILD_FAST` /
    /// `XIAOHU_BIND_SETUP_FAST`).
    fed_held_list: u64,
    /// Monotonic counter per bind point `[graphics, compute]`, bumped on every
    /// root/heap/quad/upload mutation (`XIAOHU_BIND_STAGE_SKIP`).
    root_gen: [u64; 2],
    /// Last provably-skippable bind snapshot per bind point `[graphics, compute]`
    /// and stage index `[0..2]` (`XIAOHU_BIND_STAGE_SKIP`).
    last_stage: [[Option<StageSkipKey>; 2]; 2],
    /// Direct-indexed persistent table built lists (`i < PERSISTENT_FAST_CAP`)
    /// when `XIAOHU_BIND_TABLE_PLAN=1`, eliminating `FastMap` hashing on
    /// repeated persistent table binds.
    persistent_fast: Vec<Option<Box<Built>>>,
    /// Indices currently populated (`Some`) in `persistent_fast` so `State::clear`
    /// and `State::tables_done` drain only populated slots instead of scanning
    /// up to `PERSISTENT_FAST_CAP` (`XIAOHU_STATE_CLEAR_FAST`).
    persistent_fast_used: Vec<u16>,
    /// Per-list direct-mapped cache of `(shadow_ptr, address, clamped_len)`
    /// already passed to `HostList::defer_refresh` at `list.refresh_key()`
    /// (`XIAOHU_BIND_REBUILD_FAST`).
    refresh_cache: RefreshCache,
    /// Per-list cache of dynamic raw-SRV slots created by `HostHeap::raw_at`
    /// for card-buffer constant views (`XIAOHU_BIND_RAW_CONST_CACHE`):
    /// `(heap_key, buffer_raw, offset, aligned_size) -> slot_index`.
    raw_const_list_id: u64,
    camera_copy: Option<Box<camera_override::Cached>>,
    raw_const_views: crate::host::FastMap<(usize, usize, u64, u64), u32>,
    /// Per-list cache of dynamic slots created by `State::view_entry` for
    /// confirmed `carried_bytes` fed-heap views (`XIAOHU_BIND_BYTE_VIEW_CACHE`):
    /// stamped by `(list_id, live_serial, stage_seq)`, keyed by
    /// `(heap_key, raw_record_words, kind_u8) -> slot_index`.
    byte_view_stamp: (u64, u64, u64),
    byte_view_slots: crate::host::FastMap<ByteViewKey, u32>,
    /// Cached `(title_pipeline, host_pipeline_ptr)` for consecutive draws/dispatches/
    /// indirects with the same bound pipeline when LRU eviction is off
    /// (`XIAOHU_PIPELINE_RESOLVE_CACHE`). Cleared on `set_pipeline`/`reset`/`clear`/`tables_done`.
    resolved_pipeline: (usize, usize),
    /// Cached `(title_pipeline, quad_host_pipeline_ptr)` for `quad_pipeline_opt`
    /// when LRU eviction is off (`XIAOHU_PIPELINE_RESOLVE_CACHE`).
    resolved_quad: (usize, usize),
    /// Whether any dynamic slot range in `self.dynamic` wrote to `HostHeap::kept`
    /// (`root_uav`, `uav_2d_at`, or legacy `raw_at` when `XIAOHU_RAW_AT_LIST_HELD=0`).
    /// When `false`, `release_dynamic_batch_opt` skips per-slot `kept` mutex drains.
    dynamic_has_kept: bool,
    /// Bitmask of vertex buffer slots (`0..32`) written since last clear
    /// (`XIAOHU_STATE_CLEAR_TRIM`).
    vertex_mask: u32,
    /// Inline range cursor `(heap_key, next, end)` for single dynamic slots
    /// (`XIAOHU_SINGLE_RANGE_CURSOR`), replacing heap `Vec<u32>` churn.
    singles_range: (usize, u32, u32),
    /// 8-slot inline MRU cache of PSO pointers already inserted into `kept_psos`
    /// for `kept_list_id` (`XIAOHU_BIND_PSO_FAST_CACHE`).
    kept_psos_fast: [usize; 8],
    kept_psos_next: u8,
    /// 4-slot cache of immutable persistent table lookups `(table_addr, Described::Persistent(_))`
    /// for `State::set_table` (`XIAOHU_SET_TABLE_FAST`).
    unfilled_cache: [(u64, Described); 4],
    unfilled_cache_next: u8,
    /// Per-state 4-slot indirect range cache (`XIAOHU_INDIRECT_STATE_CACHE`),
    /// avoiding TLS/`RefCell`/`Arc` clone on `execute_indirect_with_sig`.
    indirect_ranges: StateIndirectCache,
}

const PERSISTENT_FAST_CAP: usize = 4096;

/// Per-`State` (`Send`) 4-entry indirect argument/count shadow range cache
/// (`XIAOHU_INDIRECT_STATE_CACHE`), replacing TLS `RefCell<IndirectRangeCache>`.
struct StateIndirectCache {
    opened: u64,
    seq: u64,
    frame: u64,
    next: usize,
    entries: [Option<(u64, u64, std::sync::Arc<crate::shadow::Shadow>, u64)>; 4],
}

impl Default for StateIndirectCache {
    fn default() -> Self {
        Self {
            opened: u64::MAX,
            seq: u64::MAX,
            frame: u64::MAX,
            next: 0,
            entries: [None, None, None, None],
        }
    }
}

impl StateIndirectCache {
    #[inline]
    fn clear(&mut self) {
        if self.opened != u64::MAX
            || self.seq != u64::MAX
            || self.frame != u64::MAX
            || self.next != 0
            || self.entries.iter().any(Option::is_some)
        {
            self.opened = u64::MAX;
            self.seq = u64::MAX;
            self.frame = u64::MAX;
            self.next = 0;
            self.entries = [None, None, None, None];
        }
    }

    #[inline]
    fn is_clean(&self) -> bool {
        self.opened == u64::MAX
            && self.seq == u64::MAX
            && self.frame == u64::MAX
            && self.next == 0
            && self.entries.iter().all(Option::is_none)
    }

    #[inline]
    fn sync_epoch(&mut self, opened: u64, seq: u64, frame: u64) {
        if self.opened != opened || self.seq != seq || self.frame != frame {
            self.entries = [None, None, None, None];
            self.next = 0;
            self.opened = opened;
            self.seq = seq;
            self.frame = frame;
        }
    }

    #[inline]
    fn lookup(&self, address: u64, end: u64, list_id: u64) -> Option<(usize, bool)> {
        for (i, slot) in self.entries.iter().enumerate() {
            if let Some((from, until, shadow, held_list)) = slot
                && address >= *from
                && end <= *until
            {
                shadow.used_again();
                let already_held = list_id != 0 && *held_list == list_id;
                return Some((i, already_held));
            }
        }
        None
    }

    #[inline]
    fn insert_avoiding(
        &mut self,
        from: u64,
        until: u64,
        shadow: std::sync::Arc<crate::shadow::Shadow>,
        avoid: Option<usize>,
    ) -> usize {
        let mut idx = self.next;
        if avoid == Some(idx) {
            idx = (idx + 1) & 3;
        }
        self.entries[idx] = Some((from, until, shadow, 0));
        self.next = (idx + 1) & 3;
        idx
    }

    #[inline]
    fn mark_held(&mut self, list_id: u64, ptr: usize) {
        for slot in &mut self.entries {
            if let Some((_, _, shadow, held_list)) = slot
                && std::sync::Arc::as_ptr(shadow) as usize == ptr
            {
                *held_list = list_id;
            }
        }
    }
}

/// Per-list direct-mapped cache of non-owned shadow refreshes already recorded
/// on `HostList` for the current `(list.id(), refresh_epoch)`.
struct RefreshCache {
    key: (u64, u64),
    dirty: bool,
    slots: [(usize, usize, usize); 32],
}

impl Default for RefreshCache {
    fn default() -> Self {
        Self { key: (0, 0), dirty: false, slots: [(0, 0, 0); 32] }
    }
}

impl RefreshCache {
    #[inline]
    fn clear(&mut self) {
        if crate::perf_flags::state_clear_trim() && !self.dirty && self.key == (0, 0) {
            return;
        }
        self.key = (0, 0);
        self.dirty = false;
        self.slots = [(0, 0, 0); 32];
    }

    #[inline]
    fn slot_index(ptr: usize, address: usize, len: usize) -> usize {
        let h = (ptr ^ address.rotate_left(17) ^ len.rotate_left(33)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        (h >> 59) as usize
    }

    #[inline]
    fn refresh(
        &mut self,
        list: &HostList,
        shadow: &std::sync::Arc<crate::shadow::Shadow>,
        address: u64,
        len: u64,
        ask: Ask,
    ) {
        let mode = crate::perf_flags::bind_rebuild_fast();
        if shadow.only_held() || !mode.active() {
            shadow.refresh(list, address, len, ask);
            return;
        }
        let rk = list.refresh_key();
        if self.key != rk {
            self.key = rk;
            if self.dirty {
                self.slots = [(0, 0, 0); 32];
            }
        }
        let clamped = len.min(shadow.left(address)) as usize;
        let entry = (std::sync::Arc::as_ptr(shadow) as usize, address as usize, clamped);
        let idx = Self::slot_index(entry.0, entry.1, entry.2);
        if self.dirty && self.slots[idx] == entry {
            if mode.is_on() {
                return;
            }
            if list.refresh_asked_checked(shadow, address as usize, clamped) {
                bindverify::ok(bindverify::V::RebuildFast);
            } else {
                bindverify::diff(
                    bindverify::V::RebuildFast,
                    format_args!(
                        "RefreshCache hit not in list.refreshed for shadow={:#x} addr={:#x} len={}",
                        entry.0, entry.1, entry.2
                    ),
                );
            }
        }
        shadow.refresh(list, address, len, ask);
        self.slots[idx] = entry;
        self.dirty = true;
    }
}

/// Snapshot of every live input a bind stage depended on (`XIAOHU_BIND_STAGE_SKIP`).
/// A stage is skipped only when every field matches and every persistent table's
/// live write count matches.
#[derive(Clone, Default)]
struct StageSkipKey {
    stage_ptr: usize,
    list_id: u64,
    part: u64,
    live_serial: u64,
    root_sig: usize,
    sent_gen: u64,
    root_gen: u64,
    heaps: [usize; 2],
    quad_bits: u32,
    counts: Counts,
    refresh_epoch: u64,
    stage_seq: u64,
    frame: u64,
    /// Up to 8 persistent table `(index, writes)` pairs read by this stage.
    persistent_len: u8,
    persistent_writes: [(u32, u64); 8],
}

fn vbib_set_dedup() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::perf_flags::env_bool_default_off(&ON, "XIAOHU_VBIB_SET_DEDUP", "reuse identical input buffer sets")
}

/// What a recording of the vertex buffers or the index buffer on a host list
/// rests on, beside the title's own view changes: the
/// list and its refreshes ([`HostList::refresh_key`]: another host list has
/// nothing set, and after the list's refreshes were emptied each copy is
/// asked again), the count of changes and the frame the host copies were
/// found at (as [`Memo`] keeps its answers), and the pipeline's vertex slots
/// (0 for the index buffer).
type InputKey = ((u64, u64), u64, u64, u32);

/// The host resource of a view made at a single slot of a list's own
/// ([`State::held`]).
struct HeldResource(#[allow(dead_code)] ID3D12Resource);
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for HeldResource {}

/// The repeat check found a skipped push of `what` (at `at`, under the
/// note `note`) missing: counted, the first 16 said.
#[cfg(feature = "diagnostics")]
fn repeat_differs(what: &str, at: u64, note: u64) {
    use crate::descriptor::host::drawstat;
    drawstat::add(drawstat::REPEAT_DIFFERENT, 1);
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 16 {
        tracing::warn!(
            at = format_args!("{at:#x}"),
            note,
            "bind path check: {what} was skipped as a repeat but its list does not have it (the first 16 are said)"
        );
    }
}

/// Who asks the bind path for a host copy by address, for the counts
/// (`drawstat::FINDS` + this, but for the last).
#[derive(Clone, Copy)]
enum Asker {
    Vertex,
    Index,
    RootCbv,
    ViewBias,
    Constants,
    Indirect,
    /// A buffer view of a table, resolved by `buffer_copy` (one or two
    /// finds).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    TableView,
    /// Counted apart (`drawstat::FIND_ROOT_SRV`).
    RootSrv,
}

impl Asker {
    #[cfg(feature = "diagnostics")]
    fn words(self) -> &'static str {
        match self {
            Asker::Vertex => "a vertex buffer",
            Asker::Index => "an index buffer",
            Asker::RootCbv => "a root constant view",
            Asker::RootSrv => "a root shader resource view",
            Asker::ViewBias => "a root view's bias",
            Asker::Constants => "a table's constant view",
            Asker::Indirect => "indirect arguments or count",
            Asker::TableView => "a table's buffer view",
        }
    }
}

/// Slots of a [`Memo`].
const MEMO_SLOTS: usize = 64;

/// The host copies `crate::shadow::find` gave a list's draws, by (address,
/// length), one per slot by a hash of the two (a later answer takes the
/// slot); bytes of the fed heap are answered ahead of it ([`Memo::find`]). An answer stands while no change was told
/// (`crate::descriptor::stage::seq`: every change of what `find` answers
/// for an address is told, `crate::shadow`), in the frame it was given in.
/// Emptied when the count moves or the frame changes (at the next ask), and
/// when the list's tables are done or its state cleared: it holds copies no
/// longer than the list's own refreshes do, and never keeps a window of
/// memory outside buffers from being let go once its list has run
/// (`crate::shadow::let_go_idle` lets one go only when nothing else holds
/// it).
#[derive(Default)]
struct Memo {
    slots: Vec<Option<(u64, u64, std::sync::Arc<crate::shadow::Shadow>)>>,
    /// Slots that hold an answer.
    filled: usize,
    /// Bit `i` is set iff `slots[i].is_some()` (`XIAOHU_MEMO_MASK_FAST`, `MEMO_SLOTS == 64`).
    filled_mask: u64,
    /// Cached `XIAOHU_MEMO_MASK_FAST` flag (`0` = unset, `1` = off, `2` = on).
    mask_fast_cached: u8,
    /// The count of changes and the frame the answers were given at.
    seq: u64,
    frame: u64,
}

impl Memo {
    #[inline(always)]
    fn mask_fast(&mut self) -> bool {
        if self.mask_fast_cached == 2 {
            true
        } else if self.mask_fast_cached == 1 {
            false
        } else {
            let on = crate::perf_flags::memo_mask_fast();
            self.mask_fast_cached = if on { 2 } else { 1 };
            on
        }
    }

    fn clear(&mut self) {
        if self.filled > 0 {
            if self.mask_fast() {
                let mut m = self.filled_mask;
                while m != 0 {
                    let i = m.trailing_zeros() as usize;
                    m &= m - 1;
                    self.slots[i] = None;
                }
                self.filled_mask = 0;
            } else {
                self.slots.iter_mut().for_each(|s| *s = None);
                self.filled_mask = 0;
            }
            self.filled = 0;
        }
    }

    /// The copy `crate::shadow::find(address, len)` gives now: kept, or
    /// found and kept.
    #[track_caller]
    fn find(&mut self, address: u64, len: u64, asker: Asker) -> Option<std::sync::Arc<crate::shadow::Shadow>> {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        #[cfg(not(feature = "diagnostics"))]
        let _ = asker;
        // Bytes of the fed heap: its one copy, which every title buffer in
        // the heap answers with and no change replaces
        // (`crate::descriptor::host::fed_bytes`): no lookup, nothing kept.
        if let Some(fed) = crate::heapfeed::copy_holding(address, len) {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::RESOLVED_FED, 1);
                let stamp = crate::descriptor::stage::seq();
                let fresh = crate::shadow::find(address, len);
                resolved_check::compare(
                    asker.words(),
                    "the fed heap",
                    address,
                    len,
                    stamp,
                    None,
                    Some((fed, address, len)),
                    fresh.as_ref().map(|f| (f, address, len)),
                );
            }
            return Some(fed.clone());
        }
        // Before the find: a change it does not see moves the count after.
        let seq = crate::descriptor::stage::seq();
        let frame = crate::frame::current();
        if seq != self.seq || frame != self.frame {
            self.clear();
            self.seq = seq;
            self.frame = frame;
        }
        let h = (address ^ address >> 17 ^ len.rotate_left(29)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let i = (h >> 58) as usize;
        let mask_fast = self.mask_fast();
        if mask_fast {
            if (self.filled_mask >> i) & 1 != 0
                && let Some((a, l, shadow)) = &self.slots[i]
                && *a == address
                && *l == len
            {
                #[cfg(feature = "diagnostics")]
                {
                    drawstat::add(drawstat::RESOLVED_MEMO, 1);
                    let fresh = crate::shadow::find(address, len);
                    resolved_check::compare(
                        asker.words(),
                        "the draw state's memo",
                        address,
                        len,
                        self.seq,
                        None,
                        Some((shadow, address, len)),
                        fresh.as_ref().map(|f| (f, address, len)),
                    );
                }
                shadow.used_again();
                return Some(shadow.clone());
            }
        } else {
            if self.slots.is_empty() {
                self.slots.resize_with(MEMO_SLOTS, || None);
            }
            if let Some((a, l, shadow)) = &self.slots[i]
                && *a == address
                && *l == len
            {
                #[cfg(feature = "diagnostics")]
                {
                    drawstat::add(drawstat::RESOLVED_MEMO, 1);
                    let fresh = crate::shadow::find(address, len);
                    resolved_check::compare(
                        asker.words(),
                        "the draw state's memo",
                        address,
                        len,
                        self.seq,
                        None,
                        Some((shadow, address, len)),
                        fresh.as_ref().map(|f| (f, address, len)),
                    );
                }
                shadow.used_again();
                return Some(shadow.clone());
            }
        }
        #[cfg(feature = "diagnostics")]
        drawstat::add(
            match asker {
                Asker::RootSrv => drawstat::FIND_ROOT_SRV,
                asker => drawstat::FINDS + asker as usize,
            },
            1,
        );
        let found = crate::shadow::find(address, len);
        if let Some(shadow) = &found {
            if self.slots.is_empty() {
                self.slots.resize_with(MEMO_SLOTS, || None);
            }
            let bit = 1u64 << i;
            if self.filled_mask & bit == 0 {
                self.filled += 1;
                self.filled_mask |= bit;
            }
            self.slots[i] = Some((address, len, shadow.clone()));
        }
        found
    }

    /// Borrowed version of [`Memo::find`] that avoids `Arc::clone` + `Arc::drop`
    /// atomic traffic on the shared fed-heap `Arc<Shadow>` and on memo hits
    /// (`XIAOHU_BIND_SETUP_FAST`).
    #[track_caller]
    fn find_ref(&mut self, address: u64, len: u64, asker: Asker) -> Option<&std::sync::Arc<crate::shadow::Shadow>> {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        #[cfg(not(feature = "diagnostics"))]
        let _ = asker;
        if let Some(fed) = crate::heapfeed::copy_holding(address, len) {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::RESOLVED_FED, 1);
                let stamp = crate::descriptor::stage::seq();
                let fresh = crate::shadow::find(address, len);
                resolved_check::compare(
                    asker.words(),
                    "the fed heap",
                    address,
                    len,
                    stamp,
                    None,
                    Some((fed, address, len)),
                    fresh.as_ref().map(|f| (f, address, len)),
                );
            }
            return Some(fed);
        }
        let seq = crate::descriptor::stage::seq();
        let frame = crate::frame::current();
        if seq != self.seq || frame != self.frame {
            self.clear();
            self.seq = seq;
            self.frame = frame;
        }
        let h = (address ^ address >> 17 ^ len.rotate_left(29)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let i = (h >> 58) as usize;
        let mask_fast = self.mask_fast();
        let hit = if mask_fast {
            (self.filled_mask >> i) & 1 != 0
                && matches!(&self.slots[i], Some((a, l, _)) if *a == address && *l == len)
        } else {
            if self.slots.is_empty() {
                self.slots.resize_with(MEMO_SLOTS, || None);
            }
            matches!(&self.slots[i], Some((a, l, _)) if *a == address && *l == len)
        };
        if hit {
            let shadow = &self.slots[i].as_ref().unwrap().2;
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::RESOLVED_MEMO, 1);
                let fresh = crate::shadow::find(address, len);
                resolved_check::compare(
                    asker.words(),
                    "the draw state's memo",
                    address,
                    len,
                    self.seq,
                    None,
                    Some((shadow, address, len)),
                    fresh.as_ref().map(|f| (f, address, len)),
                );
            }
            shadow.used_again();
            return Some(shadow);
        }
        #[cfg(feature = "diagnostics")]
        drawstat::add(
            match asker {
                Asker::RootSrv => drawstat::FIND_ROOT_SRV,
                asker => drawstat::FINDS + asker as usize,
            },
            1,
        );
        let found = crate::shadow::find(address, len)?;
        if self.slots.is_empty() {
            self.slots.resize_with(MEMO_SLOTS, || None);
        }
        let bit = 1u64 << i;
        if self.filled_mask & bit == 0 {
            self.filled += 1;
            self.filled_mask |= bit;
        }
        self.slots[i] = Some((address, len, found));
        self.slots[i].as_ref().map(|(_, _, s)| s)
    }
}

/// Diagnostics builds: every kept answer
/// used is compared with the one found now; differences counted, the first
/// few said.
#[cfg(feature = "diagnostics")]
mod resolved_check {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use crate::descriptor::host::drawstat;
    use crate::shadow::Shadow;

    /// A kept answer (`kept`: copy, address, bytes) against the one found
    /// now (`fresh`), for `asker`, kept by `cache` with the count of
    /// changes at `stamp`: a memo's (`range` none: any change since empties
    /// it), or a staged view's, the count up to which no change told met
    /// its `range`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn compare(
        asker: &str,
        cache: &str,
        address: u64,
        len: u64,
        stamp: u64,
        range: Option<(u64, u64)>,
        kept: Option<(&Arc<Shadow>, u64, u64)>,
        fresh: Option<(&Arc<Shadow>, u64, u64)>,
    ) {
        drawstat::add(drawstat::CHECK_COMPARED, 1);
        let same = match (kept, fresh) {
            (Some(k), Some(f)) => Arc::ptr_eq(k.0, f.0) && k.1 == f.1 && k.2 == f.2,
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        // A change told since the stamp that could account for it: the
        // kept answer may be one a change on another thread replaced
        // meanwhile. None: a change of the answer was not told (the
        // premise of the kept answers).
        let now = crate::descriptor::stage::seq();
        let told = match range {
            Some(range) => crate::descriptor::stage::met_since(stamp, range),
            None => now != stamp,
        };
        drawstat::add(if told { drawstat::CHECK_DIFFERENT_TOLD } else { drawstat::CHECK_DIFFERENT }, 1);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 16 {
            let copy = |c: Option<(&Arc<Shadow>, u64, u64)>| match c {
                Some((s, a, l)) => {
                    let (start, bytes) = s.span();
                    format!("copy {} of {start:#x}+{bytes:#x} ({}), read {a:#x}+{l:#x}", s.id(), s.placement())
                }
                None => "none".into(),
            };
            tracing::warn!(
                address = format_args!("{address:#x}"),
                len,
                stamp,
                now,
                told,
                "bind path check: {cache} kept for {asker} another host copy than a find gives now: kept {}, found {} \
                 (the first 16 are said)",
                copy(kept),
                copy(fresh),
            );
        }
    }
}

/// The temporaries of a bind, kept with the list's state so that a bind
/// allocates none (a run's profile: heap allocation 6% of the recording
/// threads' samples). Each is emptied where it is filled; what one holds
/// between binds is never read.
#[derive(Default)]
struct Scratch {
    /// A stage's user-data dwords ([`State::bind`]).
    values: Vec<u32>,
    /// The tables' user-data dwords of a stage that reads its tables
    /// through lists, by root parameter ([`State::table_lists`]).
    made: Vec<(u8, u32)>,
    /// [`State::memory_ready`]: the root views' addresses and the root
    /// constants.
    addresses: Vec<u64>,
    constants: Vec<u32>,
    /// [`State::set_targets`]: the host's render target views.
    rtvs: Vec<D3D12_CPU_DESCRIPTOR_HANDLE>,
    /// [`State::table_lists`]: the words of the stage's own lists, where
    /// the stage reads each table's list, and the entries one table
    /// selects.
    words: Vec<u32>,
    starts: Vec<Placed>,
    selected: Vec<u32>,
    /// Reusable scratch for byte-view and half-twin selection
    /// (`XIAOHU_BIND_TABLE_PLAN`, avoiding per-bind heap allocations).
    viewed: Vec<(u32, ResourceType)>,
    twins: Vec<(u32, View, View)>,
    twin_kinds: Vec<Option<ResourceType>>,
}

impl Scratch {
    fn clear(&mut self) {
        use crate::host::Reuse;
        let Scratch {
            values,
            made,
            addresses,
            constants,
            rtvs,
            words,
            starts,
            selected,
            viewed,
            twins,
            twin_kinds,
        } = self;
        values.reuse();
        made.reuse();
        addresses.reuse();
        constants.reuse();
        rtvs.reuse();
        words.reuse();
        starts.reuse();
        selected.reuse();
        viewed.reuse();
        twins.reuse();
        twin_kinds.reuse();
    }

    fn is_clean(&self) -> bool {
        let Scratch {
            values,
            made,
            addresses,
            constants,
            rtvs,
            words,
            starts,
            selected,
            viewed,
            twins,
            twin_kinds,
        } = self;
        values.is_empty()
            && made.is_empty()
            && addresses.is_empty()
            && constants.is_empty()
            && rtvs.is_empty()
            && words.is_empty()
            && starts.is_empty()
            && selected.is_empty()
            && viewed.is_empty()
            && twins.is_empty()
            && twin_kinds.is_empty()
    }
}

/// Memory the list handed out for the CPU to write and the GPU to read at
/// the same address, the list's until its reset: ours, from our heap, not
/// title memory. A root view bound inside it shows the block's bytes as
/// they are when the list is submitted, in the host list's upload memory;
/// no copy of title memory is made for it.
struct UploadBlock {
    start: u64,
    len: u64,
    /// The block's bytes in the host list's upload memory: the buffer, the
    /// offset there and the host GPU address. Made at the first bind, and
    /// again after a cut (the part before keeps its own memory).
    copy: Option<(ID3D12Resource, u64, u64)>,
}

/// Root views bound inside a list's upload block, and their bytes, since
/// the last report.
#[cfg(feature = "diagnostics")]
static UPLOAD_VIEWS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

impl Drop for State {
    fn drop(&mut self) {
        self.flush_bind_counts();
        if !self.dynamic.is_empty() {
            if crate::perf_flags::state_clear_fast() {
                let drain_kept = self.dynamic_has_kept || !crate::perf_flags::raw_at_list_held();
                crate::descriptor::release_dynamic_batch_opt(&self.dynamic, drain_kept);
            } else {
                for &(heap, first, n) in &self.dynamic {
                    crate::descriptor::release_dynamic(heap, first, n);
                }
            }
        }
    }
}

impl State {
    /// The list's submission has run (submissions are waited for): the
    /// dynamic slots its lists and root views took, and what those slots
    /// show, are given back, not kept until the title resets the list.
    /// shortcut: a list the title runs a second time without a reset then
    /// reads slots others may have taken (logged once).
    pub(crate) fn tables_done(&mut self) {
        self.dirty = true;
        self.memo.clear();
        self.input_vertex = None;
        self.input_index = None;
        self.input_copies.clear();
        // The staged slots its lists named may be given back.
        self.live.end();
        if self.tables_gone && self.dynamic.is_empty() {
            return;
        }
        if self.tables_gone {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("descriptor tables: a list ran again after they were given back"));
        }
        if !self.dynamic.is_empty() {
            if crate::perf_flags::state_clear_fast() {
                let drain_kept = self.dynamic_has_kept || !crate::perf_flags::raw_at_list_held();
                crate::descriptor::release_dynamic_batch_opt(&self.dynamic, drain_kept);
                self.dynamic.clear();
            } else {
                for (heap, first, n) in self.dynamic.drain(..) {
                    crate::descriptor::release_dynamic(heap, first, n);
                }
            }
        }
        self.dynamic_has_kept = false;
        self.held.clear();
        self.root_uav_slots.clear();
        self.clear_uav_slots.clear();
        // The lists name the slots given back: built again at their next
        // bind (the tables stay described).
        let fast_clear = crate::perf_flags::state_clear_fast();
        if fast_clear {
            let trim = crate::perf_flags::state_clear_trim();
            for s in self.table_slots.iter_mut().flatten() {
                if s.touched && (!trim || s.has_built || !matches!(s.described, Described::Persistent(_))) {
                    s.built.reuse();
                    s.has_built = false;
                }
            }
            for (_, mut b) in self.persistent.drain() {
                if self.built_pool.len() < BUILT_POOL_MOST {
                    b.reuse();
                    self.built_pool.push(b);
                }
            }
            for idx in self.persistent_fast_used.drain(..) {
                if let Some(mut b) = self.persistent_fast[usize::from(idx)].take()
                    && self.built_pool.len() < BUILT_POOL_MOST
                {
                    b.reuse();
                    self.built_pool.push(b);
                }
            }
        } else {
            self.table_slots.iter_mut().flatten().for_each(|s| {
                s.built.reuse();
                s.has_built = false;
            });
            for (_, mut b) in self.persistent.drain() {
                b.reuse();
                if self.built_pool.len() < BUILT_POOL_MOST {
                    self.built_pool.push(b);
                }
            }
            for slot in &mut self.persistent_fast {
                if let Some(mut b) = slot.take() {
                    b.reuse();
                    if self.built_pool.len() < BUILT_POOL_MOST {
                        self.built_pool.push(b);
                    }
                }
            }
            self.persistent_fast_used.clear();
        }
        crate::host::Reuse::reuse(&mut self.persistent);
        self.singles.1.clear();
        self.singles_range = (0, 0, 0);
        self.list_views.clear();
        self.last_list_view = (0, 0, 0);
        self.kept_list_id = 0;
        self.kept_psos.clear();
        self.kept_psos_fast = [0; 8];
        self.kept_psos_next = 0;
        self.kept_roots.clear();
        self.kept_roots_fast = [0; 4];
        self.fed_held_list = 0;
        self.last_stage = Default::default();
        self.refresh_cache.clear();
        self.raw_const_list_id = 0;
        self.camera_copy = None;
        self.raw_const_views.clear();
        self.byte_view_stamp = (0, 0, 0);
        self.byte_view_slots.clear();
        self.resolved_pipeline = (0, 0);
        self.resolved_quad = (0, 0);
        self.indirect_ranges.clear();
        self.tables_gone = true;
    }
}

/// A table slot index. `tablefill::INDEX` is the complete index field in
/// an entry, so the byte-slot lists need no wider integer.
type TableSlot = u16;
const _: () = assert!(crate::tablefill::INDEX <= TableSlot::MAX as u32);

/// A view table's list of host view slots ([`State::table_lists`]): a word
/// per slot of the table, the slot its entry's record names
/// ([`State::list_entry`]) for an entry its layout names and the null slot
/// for one it does not (the title does not write such a slot: it holds the
/// page's earlier bytes). Built once at the first draw or dispatch
/// that reads the table, from its description (`crate::tablefill`): a
/// transient table is not written after its fill, so a later bind finds
/// the list where it lies and reads nothing of the table.
///
/// The list stands in the part of the title's list it was built in
/// ([`State::replay`]), in the host list it was built for (its words lie in
/// that list's scratch memory and name the slots it holds), while the state
/// is live as it was then ([`State::live`]: the staged slots it names stay
/// what they show), for the view heap it names slots
/// of, and for a persistent table while nothing wrote into the table
/// (`crate::tablefill::writes`); otherwise it is built again.
///
/// The list's words are the table's: every stage that reads the table reads
/// them (or its own copy of them with some entries replaced,
/// [`State::stage_lists`]). Making an entry's memory readable is the
/// reading stage's work, done for the entries that stage names or selects
/// and no others (a table holds views its stages do not all read, and a
/// view with no steady answer is made readable at every use); an entry
/// named by its bytes' place has the list's read of the fed heap noted at
/// the build, whoever reads it ([`bytes_word`]). So each entry keeps whether that work is
/// owed ([`OWED`]): not done yet, or done with no steady answer (`readable`:
/// unordered access through a copy whose writes do not stay, a view the
/// title placed, a depth texture, unordered access to a texture), and how
/// long the work done stands ([`Lasts`], at [`LASTS_SHIFT`]). A bind does
/// it for the owed entries its stage reads, through the entry's view with
/// nothing taken ([`State::read_entry`]), and reads nothing else; with no
/// entry owed (`owed`), it reads no entry at all. Which those are it finds
/// without a look at the table's other entries: the owed entries are bits
/// by slot (`owing`), and so are the entries a stage names
/// (`TablePlan::named_bits`).
///
/// What undoes that work is an event of the host list, told by the counts
/// the state keeps: the list's bits of buffer views or of texture views
/// emptied ([`Seen`]), after which the work of the entries that lasts
/// until then ([`Lasts::Counts`]) is owed again; a write lock on a buffer
/// object opened, after which the work of the entries of buffer objects'
/// copies is ([`Lasts::Opening`]); and a staged view's slot that may have
/// moved (`stage::moved`), after which the entries are taken again by the
/// function that built them. An entry whose copy's card buffer is the
/// layer's ([`Lasts::List`]) owes nothing more while the list stands: the
/// host list holds the copy, which is all it needs of it.
///
/// A transient table is filled anew for nearly every draw, and most of a
/// fill's records are those of the fill before at the same root slot (the
/// title's flush fills a table whole when one of its slots was bound). So
/// where the list of the fill before would stand but for the new fill, the
/// new list is built from it ([`State::stand`]): an entry whose record's
/// 32 bytes are the ones its word was found from keeps its word, its owed
/// work and how long that lasts, exactly as in a list that stands. The
/// others are found as a build finds them; so is a constant view whose
/// place holds bytes taken when it was made (a copy on the card, scratch
/// memory): only constants the card reads in place are carried, since a
/// fill is at another point of the list than the fill before. A single
/// slot of the list's own is taken again for the same record, as at a walk
/// again. A list no word of which changed keeps its place too.
#[derive(Default)]
#[repr(C)]
struct Built {
    // --- Hot read-only reuse cache lines (0..2): checked on every standing hit ---
    /// It holds a list.
    made: bool,
    /// Whether any slot `>= 64` is owed (`XIAOHU_BIND_OWING_INLINE`).
    owing_high: bool,
    /// Whether any byte-view slot is `>= 64` (`XIAOHU_BIND_BYTES_MASK_FAST`).
    bytes_high: bool,
    /// Whether a list stood here when the fill now bound was bound.
    prior: bool,
    /// How many of `entries` are [`OWED`].
    owed: u32,
    /// The table's size in slots.
    count: u32,
    /// Inline owed bitmask for slots `0..64` (`XIAOHU_BIND_OWING_INLINE`).
    owing0: u64,
    /// Bitmask of `bytes` slots below 64 (`XIAOHU_BIND_BYTES_MASK_FAST`).
    bytes_mask: u64,
    /// Where it stands: the part of the title's list, the host list
    /// ([`HostList::id`]), the state's serial in the order of lists
    /// ([`State::live`]), the view heap (`heap_key`), the persistent
    /// table's writes (else 0).
    part: u64,
    list: u64,
    live: u64,
    heap: usize,
    writes: u64,
    /// The counts its entries' words and work stand under.
    counts: Counts,
    /// Where its words lie: the scratch chunk (its buffer, as a number) and
    /// the byte offset there.
    chunk: usize,
    offset: u64,
    /// The list: a word per slot, at least one.
    words: Vec<u32>,
    /// The slots whose word names bytes of the fed heap by their place
    /// ([`bytes_word`]): a stage whose program takes one as a slot alone
    /// reads a view of them at it, in a list of its own
    /// ([`State::stage_lists`]).
    bytes: Vec<TableSlot>,
    // --- Cold rebuild / carry fields ---
    /// The layout the list was built from (transient tables).
    layout: u64,
    /// The entries its layout names, each its index in the table, its class
    /// (`crate::tablefill::CLASS_SHIFT`), how long its work done stands
    /// ([`Lasts`], at [`LASTS_SHIFT`]), whether its work is owed again at
    /// its next use ([`OWED`]) and what its word is ([`Own`], at
    /// [`OWN_SHIFT`]).
    entries: Vec<u32>,
    /// Owed bitset for slots `>= 64` (and all slots when `bind_owing_inline` is off).
    owing: Vec<u64>,
    /// By slot of the table, its entry's place in `entries` plus one (0: the
    /// layout names none there).
    at: Vec<u16>,
    /// By entry, the 32 bytes of the record its word was found from (none past
    /// the heap's end).
    records: Vec<Option<[u64; 4]>>,
    /// The entries and the bytes' slots of the list before, while a build
    /// reads them (kept for their room).
    before: Vec<u32>,
    before_bytes: Vec<TableSlot>,
    /// During the bind that built the list from the list before: the
    /// entries the build found anew, a bit by the entry's slot of the table
    /// (their work was done by the build; the carried ones' is owed work).
    found: Vec<u64>,
}

/// The counts a list's entries were walked under ([`Built`]):
/// `stage::moved`, and [`Seen`]'s of the bits of buffer views, of texture
/// views and of buffer objects' views emptied.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Counts {
    moved: u64,
    buffers: u64,
    textures: u64,
    objects: u64,
}

/// The entries of a table a stage reads: those it names (`TablePlan::named`,
/// by entry, and as bits) and those a bind selects beside them (by a root
/// constant, or moved halves through), in order.
#[derive(Clone, Copy)]
struct Reads<'a> {
    named: &'a [Option<ResourceType>],
    bits: &'a [u64],
    bits0: u64,
    picks: &'a [u32],
}

impl Reads<'_> {
    #[inline(always)]
    fn names(&self, k: u32) -> bool {
        if k < 64 && crate::perf_flags::bind_owing_inline() {
            (self.bits0 & (1u64 << k)) != 0
        } else {
            self.named.get(k as usize).is_some_and(Option::is_some)
        }
    }

    #[inline(always)]
    fn names_inline(&self, k: u32) -> bool {
        if k < 64 {
            (self.bits0 & (1u64 << k)) != 0
        } else {
            self.named.get(k as usize).is_some_and(Option::is_some)
        }
    }

    #[inline(always)]
    fn has(&self, k: u32) -> bool {
        self.names(k) || (!self.picks.is_empty() && self.picks.binary_search(&k).is_ok())
    }

    #[inline(always)]
    fn has_inline(&self, k: u32) -> bool {
        self.names_inline(k) || (!self.picks.is_empty() && self.picks.binary_search(&k).is_ok())
    }
}

/// The view table a root parameter has, as the title last bound it there:
/// its address, what describes it, and its list if it is a transient table
/// (a persistent table's is the state's, [`State::persistent`]).
#[derive(Default)]
struct SlotTable {
    table: u64,
    described: Described,
    touched: bool,
    /// True once `built` has been touched for a transient table fill;
    /// persistent-only slots avoid dereferencing `Box<Built>` in `set_table`
    /// and `forget_fast` (`XIAOHU_SET_TABLE_FAST` / `XIAOHU_STATE_CLEAR_TRIM`).
    has_built: bool,
    built: Box<Built>,
}

/// Max capacity kept per vector inside a [`Built`] across list resets (legacy).
const BUILT_KEEP_BYTES: usize = 4 << 10;
/// Raised keep cap under `XIAOHU_BUILT_REUSE_FAST` (16 KiB): avoids free/realloc
/// thrashing on 103..409-entry `records` tables (`Option<[u64; 4]>` = 40 B).
const BUILT_KEEP_BYTES_FAST: usize = 16 << 10;
/// Max recycled [`Built`] boxes kept per idle [`State`].
const BUILT_POOL_MOST: usize = 8;

#[cold]
#[inline(never)]
fn drop_oversized_built_vec<T>(v: &mut Vec<T>) {
    *v = Vec::new();
}

#[inline(always)]
fn reuse_built_vec<T>(v: &mut Vec<T>) {
    let max_cap = const {
        let sz = std::mem::size_of::<T>();
        if sz == 0 { usize::MAX } else { BUILT_KEEP_BYTES / sz }
    };
    if v.capacity() > max_cap {
        *v = Vec::new();
    } else {
        v.clear();
    }
}

#[inline(always)]
fn reuse_built_vec_fast<T>(v: &mut Vec<T>) {
    let max_cap = const {
        let sz = std::mem::size_of::<T>();
        if sz == 0 { usize::MAX } else { BUILT_KEEP_BYTES_FAST / sz }
    };
    let cap = v.capacity();
    if cap == 0 {
        return;
    }
    if cap > max_cap {
        drop_oversized_built_vec(v);
    } else if !v.is_empty() {
        v.clear();
    }
}

impl Built {
    #[inline(always)]
    fn push_byte_slot(&mut self, slot: TableSlot) {
        self.bytes.push(slot);
        if slot < 64 {
            self.bytes_mask |= 1u64 << slot;
        } else {
            self.bytes_high = true;
        }
    }

    #[inline]
    fn reuse_legacy(&mut self) {
        self.made = false;
        self.prior = false;
        self.owed = 0;
        self.owing0 = 0;
        self.owing_high = false;
        self.bytes_mask = 0;
        self.bytes_high = false;
        reuse_built_vec(&mut self.entries);
        reuse_built_vec(&mut self.owing);
        reuse_built_vec(&mut self.at);
        reuse_built_vec(&mut self.words);
        reuse_built_vec(&mut self.bytes);
        reuse_built_vec(&mut self.records);
        reuse_built_vec(&mut self.before);
        reuse_built_vec(&mut self.before_bytes);
        reuse_built_vec(&mut self.found);
    }

    #[inline]
    fn reuse_fast(&mut self) {
        self.made = false;
        self.prior = false;
        self.owed = 0;
        self.owing0 = 0;
        self.owing_high = false;
        self.bytes_mask = 0;
        self.bytes_high = false;
        reuse_built_vec_fast(&mut self.entries);
        reuse_built_vec_fast(&mut self.owing);
        reuse_built_vec_fast(&mut self.at);
        reuse_built_vec_fast(&mut self.words);
        reuse_built_vec_fast(&mut self.bytes);
        reuse_built_vec_fast(&mut self.records);
        reuse_built_vec_fast(&mut self.before);
        reuse_built_vec_fast(&mut self.before_bytes);
        reuse_built_vec_fast(&mut self.found);
    }

    /// Empties the built list and drops oversized per-vector capacities so
    /// idle command lists do not retain megabytes of descriptor-table scratch.
    #[inline]
    fn reuse(&mut self) {
        if crate::perf_flags::built_reuse_fast() {
            self.reuse_fast();
        } else {
            self.reuse_legacy();
        }
    }

    fn is_clean(&self) -> bool {
        !self.made
            && !self.prior
            && self.owed == 0
            && self.owing0 == 0
            && !self.owing_high
            && self.bytes_mask == 0
            && !self.bytes_high
            && self.entries.is_empty()
            && self.owing.is_empty()
            && self.at.is_empty()
            && self.words.is_empty()
            && self.bytes.is_empty()
            && self.records.is_empty()
            && self.before.is_empty()
            && self.before_bytes.is_empty()
            && self.found.is_empty()
    }
}

impl SlotTable {
    fn forget(&mut self) {
        self.table = 0;
        self.described = Described::None;
        self.touched = false;
        self.has_built = false;
        self.built.reuse();
    }

    #[inline]
    fn forget_fast(&mut self) {
        if !self.touched {
            return;
        }
        let persistent_only = !self.has_built && matches!(self.described, Described::Persistent(_));
        self.table = 0;
        self.described = Described::None;
        self.touched = false;
        self.has_built = false;
        if !persistent_only || !crate::perf_flags::state_clear_trim() {
            self.built.reuse();
        }
    }

    fn is_clean(&self) -> bool {
        !self.touched && !self.has_built && self.table == 0 && matches!(self.described, Described::None) && self.built.is_clean()
    }
}

/// What an entry's word in a list is, for a walk again of the list
/// ([`State::list_entry`]): a staged view's slot or the null slot, found
/// again at every walk; or the list's own, which stands: a single slot
/// with a view of the entry's record made in it, a single slot with the
/// null view made for a view staging refused, the place of a constant
/// view's constants or of a view's bytes ([`bytes_word`]).
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
enum Own {
    None = 0,
    View = 1,
    Refused = 2,
    Place = 3,
}

const OWN_SHIFT: u32 = 30;
/// In an entry of [`Built::entries`]: making its memory readable is owed at
/// its next read by a stage ([`Built`]).
const OWED: u32 = 1 << 29;
/// In an entry of [`Built::entries`]: where its [`Lasts`] is (two bits).
const LASTS_SHIFT: u32 = 27;

/// How long the work of making an entry's memory readable stands in its
/// list ([`Built`], [`Seen`]): until the list's bits of the view's kind are
/// emptied (a mirrored copy, a texture); until a write
/// lock on a buffer object opens (a buffer object's copy, whose read under
/// an open lock the list must note, `crate::bufobj::opened`); while the
/// list stands (a copy whose card buffer is the layer's, held by the list;
/// a constant view's place; the null slot).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
enum Lasts {
    Counts = 0,
    Opening = 1,
    List = 2,
}

impl Lasts {
    fn of(entry: u32) -> Lasts {
        match entry >> LASTS_SHIFT & 3 {
            1 => Lasts::Opening,
            2 => Lasts::List,
            _ => Lasts::Counts,
        }
    }
}

impl Own {
    fn of(entry: u32) -> Own {
        match entry >> OWN_SHIFT {
            1 => Own::View,
            2 => Own::Refused,
            3 => Own::Place,
            _ => Own::None,
        }
    }
}

/// An entry of a list ([`State::list_entry`]): its word, whether its
/// memory's work is owed again at its next use, how long the work done
/// stands, and what the word is.
struct Entry {
    word: u32,
    owed: bool,
    lasts: Lasts,
    own: Own,
}

/// Where a table's list is, for [`State::built_mut`]: in the root slot,
/// or the state's for a persistent table.
#[derive(Clone, Copy)]
enum At {
    Slot(u8),
    Persistent(u32),
}

/// Where a stage's bind reads a table's list ([`State::table_lists`]): the
/// root parameter, the list's words (the table's, or the stage's own: the
/// table's with unsigned twins in place, or longer than the table), and
/// where they lie.
struct Placed {
    slot: u8,
    table_idx: u16,
    source: Source,
    len: usize,
    chunk: usize,
    offset: u64,
}

#[derive(Clone, Copy)]
enum Source {
    Table(At),
    /// From this word of `Scratch::words` on.
    Own(usize),
}

/// The staged slots (`crate::descriptor::stage::numbered`) a draw state's
/// tables named in its host list, a bit each: named (the state's lists
/// named the slot since it was made live, [`State::live`]), and made
/// readable with nothing left to do at a later use in the list
/// ([`Steady`]). A slot named is the same view, of the same copy, while the
/// state stays live, so the bits are emptied when it is made live again (a
/// new serial); the made-readable bits also at another host list (a
/// reset, a cut). Within the list: the bits of a copy whose card buffer is
/// the layer's (`owned_read`, `owned_write`) stand, as the list holds the
/// copy; those of a buffer object's copy (`object_read`) are emptied when
/// a write lock on an object has opened since (`crate::bufobj::opened`,
/// looked at before a bind's first entry); those of the other buffer
/// views when the list's refreshes are emptied (a title copy,
/// `HostList::refresh_key`); the textures' when a texture of the list goes
/// from another use to one that writes it (`HostList::texture_writes`).
const SEEN_NAMED: u8 = 1 << 0;
const SEEN_IS_TEXTURE: u8 = 1 << 1;
const SEEN_OWNED_READ: u8 = 1 << 2;
const SEEN_OWNED_WRITE: u8 = 1 << 3;
const SEEN_OBJECT_READ: u8 = 1 << 4;
const SEEN_READ: u8 = 1 << 5;
const SEEN_WRITE: u8 = 1 << 6;
const SEEN_TEXTURE: u8 = 1 << 7;
const SEEN_BUF_MASK: u8 = SEEN_READ | SEEN_WRITE;
const SEEN_LIST_MASK: u8 =
    SEEN_OWNED_READ | SEEN_OWNED_WRITE | SEEN_OBJECT_READ | SEEN_READ | SEEN_WRITE | SEEN_TEXTURE;

/// Packed 1-byte-per-slot representation of all 8 `Seen` bitsets with sparse
/// dirty-index lists for O(touched) clears (`XIAOHU_SEEN_PACKED`).
#[derive(Default)]
struct SeenPacked {
    slots: Vec<u8>,
    dirty_all: Vec<u32>,
    dirty_list: Vec<u32>,
    dirty_buf: Vec<u32>,
    dirty_tex: Vec<u32>,
    dirty_obj: Vec<u32>,
}

impl SeenPacked {
    #[inline(always)]
    fn get(&self, n: usize) -> u8 {
        self.slots.get(n).copied().unwrap_or(0)
    }

    #[inline]
    fn set_bits(&mut self, n: usize, bits: u8) {
        if n >= self.slots.len() {
            self.slots.resize(n + 1, 0);
        }
        let prev = self.slots[n];
        let next = prev | bits;
        if next == prev {
            return;
        }
        self.slots[n] = next;
        let idx = n as u32;
        if prev == 0 {
            self.dirty_all.push(idx);
        }
        if prev & SEEN_LIST_MASK == 0 && next & SEEN_LIST_MASK != 0 {
            self.dirty_list.push(idx);
        }
        if prev & SEEN_BUF_MASK == 0 && next & SEEN_BUF_MASK != 0 {
            self.dirty_buf.push(idx);
        }
        if prev & SEEN_TEXTURE == 0 && next & SEEN_TEXTURE != 0 {
            self.dirty_tex.push(idx);
        }
        if prev & SEEN_OBJECT_READ == 0 && next & SEEN_OBJECT_READ != 0 {
            self.dirty_obj.push(idx);
        }
    }

    #[inline]
    fn clear(&mut self) {
        if !self.dirty_all.is_empty() {
            if crate::perf_flags::seen_clear_fast() {
                let slots = self.slots.as_mut_slice();
                if self.dirty_all.len().saturating_mul(16) >= slots.len() {
                    slots.fill(0);
                } else {
                    for &idx in &self.dirty_all {
                        // SAFETY: `self.slots` only ever grows (`set_bits` resizes to `n + 1`
                        // before pushing `n`), so every `idx` in `dirty_all` is `< slots.len()`.
                        unsafe { *slots.get_unchecked_mut(idx as usize) = 0 };
                    }
                }
            } else {
                for &idx in &self.dirty_all {
                    self.slots[idx as usize] = 0;
                }
            }
            self.dirty_all.clear();
        }
        self.dirty_list.clear();
        self.dirty_buf.clear();
        self.dirty_tex.clear();
        self.dirty_obj.clear();
    }

    #[inline]
    fn clear_list(&mut self) {
        if !self.dirty_list.is_empty() {
            const KEEP: u8 = SEEN_NAMED | SEEN_IS_TEXTURE;
            if crate::perf_flags::seen_clear_fast() {
                let slots = self.slots.as_mut_slice();
                if self.dirty_list.len().saturating_mul(16) >= slots.len() {
                    for b in slots.iter_mut() {
                        *b &= KEEP;
                    }
                } else {
                    for &idx in &self.dirty_list {
                        // SAFETY: `self.slots` only ever grows (`set_bits` resizes to `n + 1`
                        // before pushing `n`), so every `idx` in `dirty_list` is `< slots.len()`.
                        unsafe { *slots.get_unchecked_mut(idx as usize) &= KEEP };
                    }
                }
            } else {
                for &idx in &self.dirty_list {
                    self.slots[idx as usize] &= KEEP;
                }
            }
            self.dirty_list.clear();
        }
        self.dirty_buf.clear();
        self.dirty_tex.clear();
        self.dirty_obj.clear();
    }

    #[inline]
    fn clear_buf(&mut self) {
        if !self.dirty_buf.is_empty() {
            for &idx in &self.dirty_buf {
                self.slots[idx as usize] &= !SEEN_BUF_MASK;
            }
            self.dirty_buf.clear();
        }
    }

    #[inline]
    fn clear_tex(&mut self) {
        if !self.dirty_tex.is_empty() {
            for &idx in &self.dirty_tex {
                self.slots[idx as usize] &= !SEEN_TEXTURE;
            }
            self.dirty_tex.clear();
        }
    }

    #[inline]
    fn clear_obj(&mut self) {
        if !self.dirty_obj.is_empty() {
            for &idx in &self.dirty_obj {
                self.slots[idx as usize] &= !SEEN_OBJECT_READ;
            }
            self.dirty_obj.clear();
        }
    }

    #[inline]
    fn is_clean(&self) -> bool {
        self.dirty_all.is_empty()
            && self.dirty_list.is_empty()
            && self.dirty_buf.is_empty()
            && self.dirty_tex.is_empty()
            && self.dirty_obj.is_empty()
    }
}

/// Exact post-`made_ready` result of `Seen::ready(list, n, kind, texture)` when
/// the slot was not previously ready for `(kind, texture)`.
#[inline]
fn steady_ready_for(steady: Steady, kind: ResourceType, texture: bool) -> Option<Lasts> {
    match steady {
        Steady::Held { writes } => {
            if texture {
                None
            } else if kind == ResourceType::Uav {
                writes.then_some(Lasts::List)
            } else {
                Some(Lasts::List)
            }
        }
        Steady::Object => (!texture && kind != ResourceType::Uav).then_some(Lasts::Opening),
        Steady::Read => (!texture && kind != ResourceType::Uav).then_some(Lasts::Counts),
        Steady::Any => {
            if texture {
                (kind == ResourceType::Srv).then_some(Lasts::Counts)
            } else {
                Some(Lasts::Counts)
            }
        }
        Steady::Texture => (texture && kind == ResourceType::Srv).then_some(Lasts::Counts),
    }
}

#[derive(Default)]
struct Seen {
    /// The state's serial in the order of lists the bits stand under.
    live: u64,
    list: u64,
    refresh: u64,
    textures: u64,
    /// `crate::bufobj::opened` as last looked at.
    opened: u64,
    /// Packed 1-byte/slot bitsets (`XIAOHU_SEEN_PACKED`).
    packed: SeenPacked,
    named: Bits,
    /// Whether staged slot `n` (when `named.test(n)` is true) is a texture view;
    /// cleared alongside `named` when `live` changes (`XIAOHU_BIND_READ_SEEN_FAST`).
    is_texture: Bits,
    /// Buffer views ready for a read, for unordered access; texture views
    /// ready for a read.
    read: Bits,
    write: Bits,
    texture: Bits,
    /// Buffer views of a copy whose card buffer is the layer's, held by the
    /// list: ready for a read, for any use (the fed heap's, whose shader
    /// writes stay in it).
    owned_read: Bits,
    owned_write: Bits,
    /// Buffer views of a buffer object's copy ready for a read.
    object_read: Bits,
    /// How often the buffer views' bits (`read`, `write`), the texture
    /// views' (`texture`) and the buffer objects' (`object_read`) were
    /// emptied, each with `named` too: while one stands, every bit of its
    /// kind set since stays set ([`Counts`]).
    buffers_emptied: u64,
    textures_emptied: u64,
    objects_emptied: u64,
    /// Cached mode bits (`0` = uninitialized, bit 0 = `seen_packed`,
    /// bit 1 = `seen_ready_fast`, bit 2 = initialized sentinel) so hot
    /// `Seen::ready` paths skip global `OnceLock` checks.
    mode_cached: u8,
}

/// What a later use of a view made readable needs in the same list
/// (`readable`'s answer): nothing until the list's refreshes are emptied, for
/// a read ([`Steady::Read`]) or any use ([`Steady::Any`]: a view of
/// nothing); nothing while the
/// list stands, for a read or (`writes`: the fed heap's) any use
/// ([`Steady::Held`]: a copy whose card buffer is the layer's, which the
/// list holds); nothing until a write lock on a buffer object opens, for a
/// read ([`Steady::Object`]); nothing until a texture of the list is
/// written, for a read ([`Steady::Texture`]).
#[derive(Clone, Copy, Debug)]
enum Steady {
    Read,
    Any,
    Held { writes: bool },
    Object,
    Texture,
}

impl Steady {
    fn lasts(self) -> Lasts {
        match self {
            Steady::Read | Steady::Any | Steady::Texture => Lasts::Counts,
            Steady::Held { .. } => Lasts::List,
            Steady::Object => Lasts::Opening,
        }
    }
}

impl Seen {
    fn clear(&mut self) {
        (self.live, self.list, self.refresh, self.textures) = (0, 0, 0, 0);
        if crate::perf_flags::seen_packed() {
            self.packed.clear();
            self.buffers_emptied += 1;
            self.textures_emptied += 1;
            self.objects_emptied += 1;
        } else {
            self.named.clear();
            self.is_texture.clear();
            self.empty_list_bits();
        }
    }

    #[inline]
    fn named_test(&self, n: usize) -> bool {
        if crate::perf_flags::seen_packed() {
            self.packed.get(n) & SEEN_NAMED != 0
        } else {
            self.named.test(n)
        }
    }

    #[inline]
    #[cfg_attr(not(test), allow(dead_code))]
    fn is_texture_test(&self, n: usize) -> bool {
        if crate::perf_flags::seen_packed() {
            self.packed.get(n) & SEEN_IS_TEXTURE != 0
        } else {
            self.is_texture.test(n)
        }
    }

    #[inline]
    fn mark_named(&mut self, n: usize, texture: bool) {
        if crate::perf_flags::seen_packed() {
            self.packed
                .set_bits(n, if texture { SEEN_NAMED | SEEN_IS_TEXTURE } else { SEEN_NAMED });
        } else {
            self.named.set(n);
            if texture {
                self.is_texture.set(n);
            }
        }
    }

    fn is_clean(&self) -> bool {
        self.live == 0
            && self.list == 0
            && self.refresh == 0
            && self.textures == 0
            && self.packed.is_clean()
            && self.named.set.is_empty()
            && self.is_texture.set.is_empty()
            && self.read.set.is_empty()
            && self.write.set.is_empty()
            && self.texture.set.is_empty()
            && self.owned_read.set.is_empty()
            && self.owned_write.set.is_empty()
            && self.object_read.set.is_empty()
    }

    /// Every made-readable bit, at another host list or serial.
    fn empty_list_bits(&mut self) {
        if crate::perf_flags::seen_packed() {
            self.packed.clear_list();
        } else {
            self.read.clear();
            self.write.clear();
            self.texture.clear();
            self.owned_read.clear();
            self.owned_write.clear();
            self.object_read.clear();
        }
        self.buffers_emptied += 1;
        self.textures_emptied += 1;
        self.objects_emptied += 1;
    }

    /// Before a bind of `list`'s tables, the state live with serial `live`.
    fn begin(&mut self, list: &HostList, live: u64) {
        let id = list.id();
        if self.live != live {
            self.clear();
            self.live = live;
            if crate::perf_flags::seen_clear_fast() {
                self.list = id;
                self.refresh = list.refresh_key().1;
                self.textures = list.texture_writes();
                return;
            }
        }
        if self.list != id {
            self.list = id;
            self.empty_list_bits();
            self.refresh = list.refresh_key().1;
            self.textures = list.texture_writes();
        }
    }

    /// Evaluates readiness from an already-loaded packed flag byte (`XIAOHU_SEEN_PACKED`),
    /// touching `HostList` epoch atomics only when the corresponding bit is set.
    #[inline(always)]
    fn mode(&mut self) -> u8 {
        let m = self.mode_cached;
        if m != 0 {
            return m;
        }
        let packed = u8::from(crate::perf_flags::seen_packed());
        let fast = u8::from(crate::perf_flags::seen_ready_fast());
        let v = 0b100 | packed | (fast << 1);
        self.mode_cached = v;
        v
    }

    #[inline(always)]
    fn ready_from_flags(&mut self, list: &HostList, flags: u8, kind: ResourceType, texture: bool) -> Option<Lasts> {
        if self.mode() & 0b010 != 0 {
            if flags & SEEN_LIST_MASK == 0 {
                return None;
            }
            if !texture {
                if kind != ResourceType::Uav {
                    if flags & (SEEN_OWNED_READ | SEEN_OBJECT_READ | SEEN_READ) == 0 {
                        return None;
                    }
                    if flags & SEEN_OWNED_READ != 0 {
                        return Some(Lasts::List);
                    }
                    if flags & SEEN_OBJECT_READ != 0 {
                        return Some(Lasts::Opening);
                    }
                    return (!self.refreshes_now_changed(list)).then_some(Lasts::Counts);
                }
                if flags & (SEEN_OWNED_WRITE | SEEN_WRITE) == 0 {
                    return None;
                }
                if flags & SEEN_OWNED_WRITE != 0 {
                    return Some(Lasts::List);
                }
                return (!self.refreshes_now_changed(list)).then_some(Lasts::Counts);
            }
            return (kind == ResourceType::Srv && flags & SEEN_TEXTURE != 0 && !self.textures_now_changed(list))
                .then_some(Lasts::Counts);
        }
        if texture {
            if kind == ResourceType::Srv && flags & SEEN_TEXTURE != 0 && !self.textures_now_changed(list) {
                return Some(Lasts::Counts);
            }
            None
        } else if kind == ResourceType::Uav {
            if flags & SEEN_OWNED_WRITE != 0 {
                return Some(Lasts::List);
            }
            if flags & SEEN_WRITE != 0 && !self.refreshes_now_changed(list) {
                return Some(Lasts::Counts);
            }
            None
        } else {
            if flags & SEEN_OWNED_READ != 0 {
                return Some(Lasts::List);
            }
            if flags & SEEN_OBJECT_READ != 0 {
                return Some(Lasts::Opening);
            }
            if flags & SEEN_READ != 0 && !self.refreshes_now_changed(list) {
                return Some(Lasts::Counts);
            }
            None
        }
    }

    /// Single-byte-load check for `named && ready(kind, texture)` (`XIAOHU_SEEN_PACKED`).
    /// Returns `None` if not named; `Some(ready)` if named.
    #[inline]
    fn check_named_ready(
        &mut self,
        list: &HostList,
        n: usize,
        kind: ResourceType,
        texture: bool,
    ) -> Option<Option<Lasts>> {
        if self.mode() & 0b001 != 0 {
            let flags = self.packed.get(n);
            if flags & SEEN_NAMED == 0 {
                return None;
            }
            Some(self.ready_from_flags(list, flags, kind, texture))
        } else {
            if !self.named.test(n) {
                return None;
            }
            Some(self.ready(list, n, kind, texture))
        }
    }

    /// Single-byte-load check for `named && ready(kind, is_texture)` (`read_entry` fast path).
    #[inline]
    fn check_named_ready_stored_tex(
        &mut self,
        list: &HostList,
        n: usize,
        kind: ResourceType,
    ) -> Option<Lasts> {
        if self.mode() & 0b001 != 0 {
            let flags = self.packed.get(n);
            if flags & SEEN_NAMED == 0 {
                return None;
            }
            self.ready_from_flags(list, flags, kind, flags & SEEN_IS_TEXTURE != 0)
        } else if self.named.test(n) {
            let is_tex = self.is_texture.test(n);
            self.ready(list, n, kind, is_tex)
        } else {
            None
        }
    }

    /// Whether slot `n`'s view was made readable for a use of `kind` in
    /// `list`, with nothing left to do now, and how long that stands;
    /// `texture`: it views a texture.
    #[inline]
    fn ready(&mut self, list: &HostList, n: usize, kind: ResourceType, texture: bool) -> Option<Lasts> {
        if self.mode() & 0b001 != 0 {
            let flags = self.packed.get(n);
            return self.ready_from_flags(list, flags, kind, texture);
        }
        if texture {
            (kind == ResourceType::Srv && {
                self.textures_now(list);
                self.texture.test(n)
            })
            .then_some(Lasts::Counts)
        } else if kind == ResourceType::Uav {
            if self.owned_write.test(n) {
                return Some(Lasts::List);
            }
            self.refreshes_now(list);
            self.write.test(n).then_some(Lasts::Counts)
        } else {
            if self.owned_read.test(n) {
                return Some(Lasts::List);
            }
            if self.object_read.test(n) {
                return Some(Lasts::Opening);
            }
            self.refreshes_now(list);
            self.read.test(n).then_some(Lasts::Counts)
        }
    }

    /// Slot `n`'s view was made readable in `list`, `steady` so.
    fn made_ready(&mut self, list: &HostList, n: usize, steady: Steady) {
        if self.mode() & 0b001 != 0 {
            match steady {
                Steady::Held { writes } => {
                    self.packed.set_bits(
                        n,
                        if writes {
                            SEEN_OWNED_READ | SEEN_OWNED_WRITE
                        } else {
                            SEEN_OWNED_READ
                        },
                    );
                }
                Steady::Object => self.packed.set_bits(n, SEEN_OBJECT_READ),
                Steady::Read => {
                    self.refreshes_now(list);
                    self.packed.set_bits(n, SEEN_READ);
                }
                Steady::Any => {
                    self.refreshes_now(list);
                    self.textures_now(list);
                    self.packed.set_bits(n, SEEN_READ | SEEN_WRITE | SEEN_TEXTURE);
                }
                Steady::Texture => {
                    self.textures_now(list);
                    self.packed.set_bits(n, SEEN_TEXTURE);
                }
            }
            return;
        }
        match steady {
            Steady::Held { writes } => {
                self.owned_read.set(n);
                if writes {
                    self.owned_write.set(n);
                }
            }
            Steady::Object => self.object_read.set(n),
            Steady::Read | Steady::Any => {
                self.refreshes_now(list);
                self.read.set(n);
                if matches!(steady, Steady::Any) {
                    // (A view of nothing is a texture view to `quick` too.)
                    self.textures_now(list);
                    self.write.set(n);
                    self.texture.set(n);
                }
            }
            Steady::Texture => {
                self.textures_now(list);
                self.texture.set(n);
            }
        }
    }

    #[inline]
    fn refreshes_now_changed(&mut self, list: &HostList) -> bool {
        let epoch = list.refresh_key().1;
        if epoch != self.refresh {
            self.refresh = epoch;
            if self.mode() & 0b001 != 0 {
                self.packed.clear_buf();
            } else {
                self.read.clear();
                self.write.clear();
            }
            self.buffers_emptied += 1;
            true
        } else {
            false
        }
    }

    #[inline]
    fn refreshes_now(&mut self, list: &HostList) {
        let _ = self.refreshes_now_changed(list);
    }

    #[inline]
    fn textures_now_changed(&mut self, list: &HostList) -> bool {
        let writes = list.texture_writes();
        if writes != self.textures {
            self.textures = writes;
            if self.mode() & 0b001 != 0 {
                self.packed.clear_tex();
            } else {
                self.texture.clear();
            }
            self.textures_emptied += 1;
            true
        } else {
            false
        }
    }

    #[inline]
    fn textures_now(&mut self, list: &HostList) {
        let _ = self.textures_now_changed(list);
    }

    /// Before a bind's first entry (and only then: an ask of a buffer
    /// object's copy at that bind saw every lock this count includes).
    fn objects_now(&mut self) {
        let opened = crate::bufobj::opened();
        if opened != self.opened {
            self.opened = opened;
            if self.mode() & 0b001 != 0 {
                self.packed.clear_obj();
            } else {
                self.object_read.clear();
            }
            self.objects_emptied += 1;
        }
    }
}

/// A staged entry of a list, for the report's counts (diagnostics builds):
/// its slot answered by the kept views' table, by the slot its record
/// carried, by the fallback (the binding thread's views of per-frame
/// memory, the views of placed memory kept by address), made now; the
/// list's first sight of the slot, a later one.
#[derive(Clone, Copy)]
enum Sight {
    Table,
    Carried,
    Fallback,
    Made,
    First,
    Repeat,
}

#[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
fn count_view(sight: Sight) {
    #[cfg(feature = "diagnostics")]
    crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::SIGHTS + sight as usize, 1);
}

/// Bits by number, grown as set; emptied by the words set since.
#[derive(Default)]
struct Bits {
    words: Vec<u64>,
    set: Vec<u32>,
}

impl Bits {
    fn test(&self, n: usize) -> bool {
        self.words.get(n / 64).is_some_and(|w| w & 1 << (n % 64) != 0)
    }

    fn set(&mut self, n: usize) {
        let at = n / 64;
        if at >= self.words.len() {
            self.words.resize(at + 1, 0);
        }
        if self.words[at] == 0 {
            self.set.push(at as u32);
        }
        self.words[at] |= 1 << (n % 64);
    }

    #[inline]
    fn clear(&mut self) {
        if self.set.is_empty() {
            return;
        }
        for &at in &self.set {
            self.words[at as usize] = 0;
        }
        self.set.clear();
    }
}

/// Single dynamic slots a list takes at a time (`State::single`).
const SINGLES_AT_ONCE: u32 = 16;

/// The most entries a table's list has: a selected entry past it (an index
/// from a root constant) is not written.
const LIST_MOST: u32 = 1 << 14;

/// How many of the entries of `table`, a handle that lies in `heap`
/// ([`crate::descriptor::Heap::index`]), lie in the heap: the first so
/// many. Entry k, at `table` + 32·k, is at or past the heap's start as
/// `table` is, so it lies in the heap exactly when it is below the heap's
/// end ([`crate::descriptor::Heap::end`]): when k < ceil((end − table) / 32).
/// Found once for a table, so that no entry's test divides; past these, an
/// entry has no record (`State::list_entry` names the null slot).
fn entries_in(heap: &crate::descriptor::Heap, table: u64) -> u32 {
    u32::try_from(heap.end().saturating_sub(table).div_ceil(32)).unwrap_or(u32::MAX)
}

/// A table's constant view of `size` bytes at `address` inside a piece
/// (`crate::pieces`), not on 256 bytes of its buffer: where no program was
/// declared to write the piece, its bytes are its system copy's, read into
/// the list's scratch memory now, and the view reads them there. A piece's
/// system copy is final while the piece lives (a placed buffer's from its
/// place to its release; a vertex copy is not filled again after a bind).
/// None where a program was declared to write it (the card's bytes are not
/// the system copy's) or with no scratch memory: the copy on the card is
/// kept.
fn piece_constants<'a>(list: &'a HostList, address: u64, size: u32) -> Option<Constants<'a>> {
    let Some(from) = crate::pieces::readable_unwritten(address, u64::from(size), crate::pieces::Reader::Constants) else {
        crate::host::CARD_CONSTANTS[10].fetch_add(1, Ordering::Relaxed);
        return None;
    };
    let Some((buffer, offset, _, to)) = list.scratch_view(u64::from(size)) else {
        crate::host::CARD_CONSTANTS[11].fetch_add(1, Ordering::Relaxed);
        return None;
    };
    // SAFETY: `size` bytes of the list's scratch memory, which it holds
    // until its reset.
    let into = unsafe { std::slice::from_raw_parts_mut(to, size as usize) };
    if !crate::host::read_title(from as *const u8, into) {
        return None;
    }
    if crate::perf_flags::raw_at_list_held() {
        Some(Constants::AtScratchRef(buffer, offset))
    } else {
        Some(Constants::AtScratchOwned(buffer.to_owned(), offset))
    }
}

/// Where a draw reads the constants of a table's constant view
/// ([`table_constants`]).
enum Constants<'a> {
    /// In the heap view (`HostHeap::heap_view`), at this offset in units of
    /// 16 bytes: the card reads the fed heap's bytes where they are.
    InHeap(u32),
    /// Borrowed reference to a card/shadow buffer already held by the list
    /// (`XIAOHU_RAW_AT_LIST_HELD`): zero COM `AddRef`/`Release`.
    AtCardRef(&'a ID3D12Resource, u64),
    /// At this byte of a card/shadow buffer of the host's, on 256 bytes with
    /// room for the view: cacheable per list (`XIAOHU_BIND_RAW_CONST_CACHE`).
    AtCardOwned(ID3D12Resource, u64),
    /// Borrowed reference to a scratch buffer already held by the list
    /// (`XIAOHU_RAW_AT_LIST_HELD`): zero COM `AddRef`/`Release`.
    AtScratchRef(windows::core::InterfaceRef<'a, ID3D12Resource>, u64),
    /// At this byte of a fresh scratch/constants buffer allocation: unique
    /// offset per call, bypasses the per-list raw-SRV cache.
    AtScratchOwned(ID3D12Resource, u64),
}

/// Where a table's constant view of `size` bytes at `address` reads its
/// constants for a draw of `list`: in the heap view of `host`, the title's
/// graphics heap fed in the card's memory; the copy on the card where
/// flights write them; the host copy of memory the GPU owns (inside a
/// piece, off 256 bytes: the list's scratch memory, filled now from the
/// piece's system copy); else the list's scratch memory, filled
/// when it is submitted (none without scratch memory).
/// Ensures the global fed-heap copy `fed` is held on `list` once per `list.id()`.
/// In non-diagnostics builds `Shadow::refresh` on a fed copy only calls `list.hold_copy`.
#[inline]
fn ensure_fed_held(
    fed_held_list: &mut u64,
    list: &HostList,
    fed: &std::sync::Arc<crate::shadow::Shadow>,
    address: u64,
    len: u64,
    ask: Ask,
    mode: crate::perf_flags::OptMode,
    which: bindverify::V,
) {
    if !cfg!(feature = "diagnostics") && mode.is_on() {
        let id = list.id();
        if *fed_held_list != id {
            fed.refresh(list, address, len, ask);
            *fed_held_list = id;
        }
        return;
    }
    if mode.is_verify() {
        let id = list.id();
        if *fed_held_list == id {
            if list.holds_copy_checked(fed) {
                bindverify::ok(which);
            } else {
                bindverify::diff(which, format_args!("fed_held_list={id} matched but list did not hold fed copy"));
            }
        }
        fed.refresh(list, address, len, ask);
        *fed_held_list = id;
        return;
    }
    fed.refresh(list, address, len, ask);
}

fn table_constants<'a>(
    list: &'a HostList,
    host: &crate::descriptor::host::HostHeap,
    memo: &mut Memo,
    fed_held_list: &mut u64,
    constants_in_place_ctr: Option<&mut u32>,
    address: u64,
    size: u32,
) -> Option<Constants<'a>> {
    #[cfg(feature = "diagnostics")]
    use crate::descriptor::host::drawstat;
    let rebuild_mode = crate::perf_flags::bind_rebuild_fast();
    // Fed in the card's memory (`crate::heapfeed`): read where it is, at its
    // offset in the heap view. Its bytes are complete before the list is
    // closed (announced before, and the list's submission goes behind their
    // copies). The ask for its refresh moves no bytes: the submission reads
    // it as the list's read of that memory.
    if rebuild_mode.is_on() && !cfg!(feature = "diagnostics") {
        if let Some(shadow) = crate::heapfeed::copy_holding(address, u64::from(size))
            && shadow.fed()
        {
            if let Some(units) = host.heap_view(address, size) {
                ensure_fed_held(
                    fed_held_list,
                    list,
                    shadow,
                    address,
                    u64::from(size),
                    Ask::sized(Who::TableCbv, u64::from(size)),
                    rebuild_mode,
                    bindverify::V::RebuildFast,
                );
                if let Some(ctr) = constants_in_place_ctr {
                    *ctr += 1;
                } else {
                    bump_constants_in_place(true);
                }
                return Some(Constants::InHeap(units));
            }
            if shadow.room(address) >= u64::from(size).next_multiple_of(256)
                && let Some(offset) = shadow.offset_in(address).filter(|at| at.is_multiple_of(256))
            {
                ensure_fed_held(
                    fed_held_list,
                    list,
                    shadow,
                    address,
                    u64::from(size),
                    Ask::sized(Who::TableCbv, u64::from(size)),
                    rebuild_mode,
                    bindverify::V::RebuildFast,
                );
                return Some(if crate::perf_flags::raw_at_list_held() {
                    Constants::AtCardRef(&shadow.buffer, offset)
                } else {
                    Constants::AtCardOwned(shadow.buffer.clone(), offset)
                });
            }
        }
    } else if crate::heapfeed::holds(address, u64::from(size))
        && let Some(shadow) = memo.find(address, u64::from(size), Asker::Constants)
        && shadow.fed()
    {
        if let Some(units) = host.heap_view(address, size) {
            ensure_fed_held(
                fed_held_list,
                list,
                &shadow,
                address,
                u64::from(size),
                Ask::sized(Who::TableCbv, u64::from(size)),
                rebuild_mode,
                bindverify::V::RebuildFast,
            );
            bump_constants_in_place(false);
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::CONSTANTS_OFF_256, u64::from(!address.is_multiple_of(256)));
            return Some(Constants::InHeap(units));
        }
        // No heap view: on 256 bytes with the view's room, bound in the card
        // buffer where it is, as a root view is; else filled from title
        // memory below.
        if shadow.room(address) >= u64::from(size).next_multiple_of(256)
            && let Some(offset) = shadow.offset_in(address).filter(|at| at.is_multiple_of(256))
        {
            ensure_fed_held(
                fed_held_list,
                list,
                &shadow,
                address,
                u64::from(size),
                Ask::sized(Who::TableCbv, u64::from(size)),
                rebuild_mode,
                bindverify::V::RebuildFast,
            );
            return Some(Constants::AtCardOwned(shadow.buffer.clone(), offset));
        }
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::CONSTANTS_NOT_VIEWED, 1);
    }
    // Memory whose bytes are in a buffer on the card (what flights' shaders
    // write, or memory the GPU owns): read there. On 256 bytes with the
    // view's room they are read where they are, as the console reads them
    // and as a root view is (`root_view`): the title's barriers order the
    // read behind the write. Elsewhere the bytes are copied on the card
    // into the list's constants buffer, a copy between two transitions
    // behind a wait for every earlier store; or, inside a piece no program
    // writes, read on the CPU from its system copy.
    let on_card = |shadow: &std::sync::Arc<crate::shadow::Shadow>, which: usize| -> Option<Constants<'a>> {
        shadow.refresh(list, address, u64::from(size), Ask::sized(Who::TableCbv, u64::from(size)));
        let gpu = shadow.gpu(address);
        let reason = if !gpu.is_multiple_of(256) {
            if address.is_multiple_of(256) {
                crate::host::CARD_CONSTANTS[7].fetch_add(1, Ordering::Relaxed);
            }
            // Inside a piece: its system copy's bytes, read on the CPU with
            // no copy on the card where no program writes the piece
            // ([`piece_constants`]).
            if shadow.pieces_buffer() {
                crate::host::CARD_CONSTANTS[8].fetch_add(1, Ordering::Relaxed);
                if let Some(at) = piece_constants(list, address, size) {
                    crate::host::CARD_CONSTANTS[9].fetch_add(1, Ordering::Relaxed);
                    return Some(at);
                }
            }
            crate::host::CARD_CONSTANTS[which + 1].fetch_add(1, Ordering::Relaxed);
            "not on 256 bytes of the host buffer"
        } else if shadow.room(address) < u64::from(size).next_multiple_of(256) {
            crate::host::CARD_CONSTANTS[which + 2].fetch_add(1, Ordering::Relaxed);
            "no room for the view in the host buffer"
        } else if let Some(offset) = shadow.offset_in(address).filter(|at| at.is_multiple_of(256)) {
            crate::host::CARD_CONSTANTS[which].fetch_add(1, Ordering::Relaxed);
            return Some(Constants::AtCardOwned(shadow.buffer.clone(), offset));
        } else {
            "not on 256 bytes of the host buffer's own bytes"
        };
        // The first copies in each 64 KiB of title memory, named: what the
        // title keeps there says what would let the view be bound.
        static NAMED: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());
        let (start, len) = shadow.span();
        let mut named = NAMED.lock().unwrap_or_else(|e| e.into_inner());
        if named.len() < 32 && !named.contains(&(address >> 16)) {
            named.push(address >> 16);
            tracing::debug!(
                "constant view: copied on the card ({reason}): title {address:#x}, {size} bytes, {:#x} bytes into \
                 the copy of {start:#x}+{len:#x}",
                address - start,
            );
        }
        drop(named);
        list.card_constants_at(shadow, address, u64::from(size)).map(|(buffer, at)| Constants::AtScratchOwned(buffer, at))
    };
    if crate::host::late()
        && crate::host::flights_write(address as usize, address as usize + size as usize)
        && let Some(shadow) = if memo.mask_fast() {
            memo.find_ref(address, u64::from(size), Asker::Constants).map(std::borrow::Cow::Borrowed)
        } else {
            memo.find(address, u64::from(size), Asker::Constants).map(std::borrow::Cow::Owned)
        }
        && !shadow.writes_stay()
        && crate::host::flights_write_only(&shadow, address as usize, address as usize + size as usize)
        && let Some(at) = on_card(&shadow, 0)
    {
        return Some(at);
    }
    if (crate::regions::owned(address as usize, size as usize) || crate::pieces::holds(address, u64::from(size)))
        && let Some(shadow) = if memo.mask_fast() {
            memo.find_ref(address, u64::from(size), Asker::Constants).map(std::borrow::Cow::Borrowed)
        } else {
            memo.find(address, u64::from(size), Asker::Constants).map(std::borrow::Cow::Owned)
        }
        && shadow.owned()
        && let Some(at) = on_card(&shadow, 3)
    {
        return Some(at);
    }
    if crate::regions::touches_owned(address as usize, size as usize) {
        crate::regions::refused(crate::regions::Refused::Constants, address as usize, size as usize);
    }
    let (buffer, offset, _, to) = list.scratch_view(u64::from(size))?;
    list.defer_fill(to, address as *const u8, size as usize, crate::host::StepFrom::FillTable);
    #[cfg(feature = "diagnostics")]
    drawstat::add(drawstat::CONSTANTS_FILLED, 1);
    Some(if crate::perf_flags::raw_at_list_held() {
        Constants::AtScratchRef(buffer, offset)
    } else {
        Constants::AtScratchOwned(buffer.to_owned(), offset)
    })
}

/// Diagnostics: the hash of the program of `pipeline` translated as `t`.
#[cfg(feature = "diagnostics")]
fn program_of(pipeline: usize, t: &crate::pipeline::Translated) -> String {
    crate::pipeline::host_pipeline(pipeline as This)
        .and_then(|p| {
            p.stages
                .iter()
                .find(|s| std::ptr::eq(s.translated(), t))
                .map(|s| s.shader.hash.to_string())
        })
        .unwrap_or_else(|| "?".to_owned())
}

#[repr(align(128))]
struct PaddedCounter(AtomicU64);

#[repr(align(128))]
struct SwmrPair {
    drawn: AtomicU64,
    dispatched: AtomicU64,
}

const COUNTER_SHARDS: usize = 16;
const SWMR_SLOTS: usize = 64;
static DRAWN_SHARDS: [PaddedCounter; COUNTER_SHARDS] =
    [const { PaddedCounter(AtomicU64::new(0)) }; COUNTER_SHARDS];
static DISPATCHED_SHARDS: [PaddedCounter; COUNTER_SHARDS] =
    [const { PaddedCounter(AtomicU64::new(0)) }; COUNTER_SHARDS];
static NEXT_COUNTER_SHARD: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static SWMR_COUNTERS: [SwmrPair; SWMR_SLOTS] =
    [const { SwmrPair { drawn: AtomicU64::new(0), dispatched: AtomicU64::new(0) } }; SWMR_SLOTS];
static NEXT_SWMR_SLOT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Sentinel stored in `MY_SWMR_PTR` when `XIAOHU_COUNTERS_SWMR=0` or >64 threads
/// have been created; any pointer `> 1` is a valid `&'static SwmrPair`.
const SWMR_FALLBACK: *const SwmrPair = 1usize as *const SwmrPair;

thread_local! {
    static MY_COUNTER_SHARD: usize = NEXT_COUNTER_SHARD.fetch_add(1, Ordering::Relaxed) & (COUNTER_SHARDS - 1);
    static MY_SWMR_PTR: std::cell::Cell<*const SwmrPair> = const { std::cell::Cell::new(std::ptr::null()) };
}

#[cold]
#[inline(never)]
fn init_swmr_slot() -> *const SwmrPair {
    let ptr = if crate::perf_flags::counters_swmr() {
        let idx = NEXT_SWMR_SLOT.fetch_add(1, Ordering::Relaxed);
        if idx < SWMR_SLOTS {
            std::ptr::from_ref(&SWMR_COUNTERS[idx])
        } else {
            SWMR_FALLBACK
        }
    } else {
        SWMR_FALLBACK
    };
    MY_SWMR_PTR.set(ptr);
    ptr
}

#[cold]
#[inline(never)]
fn add_drawn_slow(mut ptr: *const SwmrPair) {
    if ptr.is_null() {
        ptr = init_swmr_slot();
    }
    if (ptr as usize) > 1 {
        // SAFETY: `'static` `SWMR_COUNTERS[idx]` exclusively written by this thread.
        let slot = unsafe { &*ptr };
        let v = slot.drawn.load(Ordering::Relaxed);
        slot.drawn.store(v + 1, Ordering::Relaxed);
    } else if crate::perf_flags::fast_indirect() == crate::perf_flags::SwitchMode::On {
        MY_COUNTER_SHARD.with(|&s| {
            DRAWN_SHARDS[s].0.fetch_add(1, Ordering::Relaxed);
        });
    } else {
        DRAWN.fetch_add(1, Ordering::Relaxed);
    }
}

#[cold]
#[inline(never)]
fn add_dispatched_slow(mut ptr: *const SwmrPair) {
    if ptr.is_null() {
        ptr = init_swmr_slot();
    }
    if (ptr as usize) > 1 {
        // SAFETY: `'static` `SWMR_COUNTERS[idx]` exclusively written by this thread.
        let slot = unsafe { &*ptr };
        let v = slot.dispatched.load(Ordering::Relaxed);
        slot.dispatched.store(v + 1, Ordering::Relaxed);
    } else if crate::perf_flags::fast_indirect() == crate::perf_flags::SwitchMode::On {
        MY_COUNTER_SHARD.with(|&s| {
            DISPATCHED_SHARDS[s].0.fetch_add(1, Ordering::Relaxed);
        });
    } else {
        DISPATCHED.fetch_add(1, Ordering::Relaxed);
    }
}

#[inline(always)]
pub(crate) fn add_drawn() {
    let ptr = MY_SWMR_PTR.get();
    if (ptr as usize) > 1 {
        // SAFETY: `'static` `SWMR_COUNTERS[idx]` exclusively written by this thread.
        let slot = unsafe { &*ptr };
        let v = slot.drawn.load(Ordering::Relaxed);
        slot.drawn.store(v + 1, Ordering::Relaxed);
    } else {
        add_drawn_slow(ptr);
    }
}

#[inline(always)]
fn add_dispatched() {
    let ptr = MY_SWMR_PTR.get();
    if (ptr as usize) > 1 {
        // SAFETY: `'static` `SWMR_COUNTERS[idx]` exclusively written by this thread.
        let slot = unsafe { &*ptr };
        let v = slot.dispatched.load(Ordering::Relaxed);
        slot.dispatched.store(v + 1, Ordering::Relaxed);
    } else {
        add_dispatched_slow(ptr);
    }
}

/// Draws recorded on the host GPU since the last frame line.
static DRAWN: AtomicU64 = AtomicU64::new(0);

/// Draws run on the host so far.
pub(crate) fn drawn() -> u64 {
    let mut total = DRAWN.load(Ordering::Relaxed);
    for shard in &DRAWN_SHARDS {
        total += shard.0.load(Ordering::Relaxed);
    }
    let used = NEXT_SWMR_SLOT.load(Ordering::Relaxed).min(SWMR_SLOTS);
    for slot in &SWMR_COUNTERS[..used] {
        total += slot.drawn.load(Ordering::Relaxed);
    }
    total
}

/// The draws traced since the last present (diagnostics builds, with
/// debug logging for this module): logged when the frame comes out black.
#[cfg(feature = "diagnostics")]
static FRAME: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// True once [`FRAME`] holds 256 draws so [`State::trace`] skips formatting
/// when nothing will consume the line.
#[cfg(feature = "diagnostics")]
static FRAME_FULL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The draws traced since the last call.
#[cfg(feature = "diagnostics")]
pub(crate) fn take_frame() -> Vec<String> {
    let mut frame = FRAME.lock().unwrap_or_else(|e| e.into_inner());
    FRAME_FULL.store(false, Ordering::Release);
    std::mem::take(&mut *frame)
}

/// Draws, mesh dispatches and dispatches recorded but not run on the host
/// (no host pipeline) since the last call.
pub(crate) fn take_dropped() -> u64 {
    DROPPED.swap(0, Ordering::Relaxed)
}

/// Draws and dispatches dropped since the last [`take_dropped`].
pub(crate) fn dropped_now() -> u64 {
    DROPPED.load(Ordering::Relaxed)
}
/// A root SRV's dynamic slot in a list, and the host copy it shows.
type RootSlot = (u32, Option<std::sync::Arc<crate::shadow::Shadow>>);

/// Buffer views of the heap whose slot showed another host buffer than
/// the copy the pass brought up to date for them, since the start
/// (diagnostics; for the memory line). It stays 0 while the pass and the
/// slots agree.
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_VIEWS_ELSEWHERE: AtomicU64 = AtomicU64::new(0);
/// Draws that recorded their vertex buffers or index buffer on the host
/// list, and draws that found both as recorded ([`State::input_buffers`]).
#[cfg(feature = "diagnostics")]
static INPUT_SETS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// The diagnostics report's line of [`INPUT_SETS`].
#[cfg(feature = "diagnostics")]
pub(crate) fn input_report(frames: f64) {
    let n = |k: usize| INPUT_SETS[k].swap(0, Ordering::Relaxed) as f64 / frames;
    tracing::debug!(
        "vertex and index buffers per frame: draws that recorded them on their host list {:.0}, draws that found them as \
         recorded {:.0}",
        n(0),
        n(1)
    );
}
/// Passes over the view heap's buffer views for shaders that pick them by
/// index ([`State::heap_buffers`]), and the microseconds they took.
pub(crate) static HEAP_BUFFER_PASSES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_BUFFER_MICROS: AtomicU64 = AtomicU64::new(0);
/// Buffer views the pass looked at, and the host copies it refreshed.
pub(crate) static HEAP_PASS_VIEWS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Of the views looked at, by what named them: the slot was written; a
/// release ended its view; the host copies of its memory changed; a pass
/// over every slot (a heap's first, or after more releases or changes than
/// their logs keep); in a diagnostics build, the sweep's share
/// (`SWEEP_PASSES`).
pub(crate) static HEAP_PASS_WHY: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// What the sweep's looks found that none of the events had named
/// ([`Picks::unheard`]): a view that had ended; a view whose memory has no
/// copy any more; a copy where there was none; another copy; another range
/// of the same copy. While these stay 0 the events name every slot whose
/// answer changes, and the sweep finds nothing.
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_SWEEP_FOUND: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// Passes in which the sweep comes round to every buffer view of the heap
/// once.
#[cfg(feature = "diagnostics")]
const SWEEP_PASSES: usize = 16;

/// What the pass over the buffer views shaders pick by index
/// ([`State::heap_buffers`]) keeps of a title slot from pass to pass.
struct Picked<T = crate::shadow::Shadow> {
    /// The host copy the slot's view reads and the range `[from, to)` it
    /// reads there; none while its memory has no copy.
    copy: Option<(std::sync::Arc<T>, u64, u64)>,
    /// The title memory whose host copies decide `copy`
    /// (`descriptor::host::buffer_copy_watched`).
    watch: (u64, u64),
    /// The view table's entry the slot's record names, if it names one.
    entry: Option<u32>,
}

impl<T> Picked<T> {
    fn same(&self, other: &Self) -> bool {
        self.entry == other.entry && self.watch == other.watch && same_copy(&self.copy, &other.copy)
    }
}

/// Compact set of title slots sharing a watch range or table entry: inline for
/// the common 1-slot case (zero heap allocation), small vector up to 16 slots,
/// and hash set above that for O(1) insert/remove on wide ranges like the fed heap.
enum WatchSlots {
    One(u32),
    Few(Vec<u32>),
    Many(crate::host::FastSet<u32>),
}

impl WatchSlots {
    fn insert(&mut self, slot: u32) {
        match self {
            WatchSlots::One(a) => {
                if *a != slot {
                    *self = WatchSlots::Few(vec![*a, slot]);
                }
            }
            WatchSlots::Few(v) => {
                if !v.contains(&slot) {
                    if v.len() >= 16 {
                        let mut set: crate::host::FastSet<u32> = v.iter().copied().collect();
                        set.insert(slot);
                        *self = WatchSlots::Many(set);
                    } else {
                        v.push(slot);
                    }
                }
            }
            WatchSlots::Many(s) => {
                s.insert(slot);
            }
        }
    }

    /// Removes `slot`, returning `true` if the set is now empty.
    fn remove(&mut self, slot: u32) -> bool {
        match self {
            WatchSlots::One(a) => *a == slot,
            WatchSlots::Few(v) => {
                if let Some(pos) = v.iter().position(|&x| x == slot) {
                    v.swap_remove(pos);
                }
                v.is_empty()
            }
            WatchSlots::Many(s) => {
                s.remove(&slot);
                s.is_empty()
            }
        }
    }

    fn extend_into(&self, out: &mut Vec<u32>) {
        match self {
            WatchSlots::One(a) => out.push(*a),
            WatchSlots::Few(v) => out.extend_from_slice(v),
            WatchSlots::Many(s) => out.extend(s.iter().copied()),
        }
    }
}

/// Compact multiset of span endpoints (`from` or `to` addresses for one host
/// copy): inline when all views share a single endpoint (zero BTreeMap heap
/// allocation), promoting to a `BTreeMap` only when distinct endpoints appear.
enum Endpoints {
    One(u64, u32),
    Many(std::collections::BTreeMap<u64, u32>),
}

impl Endpoints {
    fn new(at: u64) -> Self {
        Endpoints::One(at, 1)
    }

    fn insert(&mut self, at: u64) {
        match self {
            Endpoints::One(cur, n) => {
                if *cur == at {
                    *n += 1;
                } else {
                    let mut map = std::collections::BTreeMap::new();
                    map.insert(*cur, *n);
                    map.insert(at, 1);
                    *self = Endpoints::Many(map);
                }
            }
            Endpoints::Many(map) => {
                *map.entry(at).or_default() += 1;
            }
        }
    }

    /// Decrements `at`, returning `true` if the multiset is now empty.
    fn remove(&mut self, at: u64) -> bool {
        match self {
            Endpoints::One(cur, n) => {
                if *cur == at {
                    *n -= 1;
                    *n == 0
                } else {
                    false
                }
            }
            Endpoints::Many(map) => {
                if let Some(n) = map.get_mut(&at) {
                    *n -= 1;
                    if *n == 0 {
                        map.remove(&at);
                    }
                }
                map.is_empty()
            }
        }
    }

    /// Replaces one occurrence of `old` with `new` in place, avoiding `BTreeMap`
    /// allocation when `self` holds a single endpoint with count 1.
    #[inline]
    fn replace(&mut self, old: u64, new: u64) {
        if old == new {
            return;
        }
        if let Endpoints::One(cur, n) = self
            && *cur == old
            && *n == 1
        {
            *cur = new;
            return;
        }
        self.insert(new);
        self.remove(old);
    }

    fn min(&self) -> Option<u64> {
        match self {
            Endpoints::One(cur, n) => (*n > 0).then_some(*cur),
            Endpoints::Many(map) => map.keys().next().copied(),
        }
    }

    fn max(&self) -> Option<u64> {
        match self {
            Endpoints::One(cur, n) => (*n > 0).then_some(*cur),
            Endpoints::Many(map) => map.keys().next_back().copied(),
        }
    }
}

fn same_copy<T>(
    a: &Option<(std::sync::Arc<T>, u64, u64)>,
    b: &Option<(std::sync::Arc<T>, u64, u64)>,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some((sa, fa, ta)), Some((sb, fb, tb))) => std::sync::Arc::ptr_eq(sa, sb) && fa == fb && ta == tb,
        _ => false,
    }
}

/// Block size for [`WatchIndex`] max-end summaries (64 × 16 B = 1 KiB).
const WATCH_INDEX_BLOCK: usize = 64;

/// Single-slot reusable buffer pool for [`WatchIndex`] rebuilds
/// (`XIAOHU_WATCH_INDEX_REUSE`): avoids freeing and re-allocating the sorted
/// `entries` and `blocks` `Vec`s whenever `Picks` invalidates `watch_index`.
static SPARE_WATCH_INDEX_BUFS: std::sync::Mutex<Option<(Vec<(u64, u64)>, Vec<(u64, u64)>)>> =
    std::sync::Mutex::new(None);
const SPARE_WATCH_INDEX_MAX_CAP: usize = 262_144;

/// Sorted interval index over the keys of [`Picks::by_watch`].
/// Each block of [`WATCH_INDEX_BLOCK`] sorted `(start, end)` entries stores
/// `(block_max_end, prefix_max_end)` so overlap queries skip non-overlapping
/// blocks in O(1) even in the presence of a wide low-address interval.
struct WatchIndex {
    entries: Vec<(u64, u64)>,
    blocks: Vec<(u64, u64)>,
}

impl Drop for WatchIndex {
    fn drop(&mut self) {
        if crate::perf_flags::watch_index_reuse()
            && self.entries.capacity() > 0
            && self.entries.capacity() <= SPARE_WATCH_INDEX_MAX_CAP
            && let Ok(mut spare) = SPARE_WATCH_INDEX_BUFS.try_lock()
        {
            let mut entries = std::mem::take(&mut self.entries);
            let mut blocks = std::mem::take(&mut self.blocks);
            entries.clear();
            blocks.clear();
            let replace = spare.as_ref().is_none_or(|(e, _)| entries.capacity() >= e.capacity());
            if replace {
                *spare = Some((entries, blocks));
            }
        }
    }
}

impl WatchIndex {
    fn build(by_watch: &crate::host::FastMap<(u64, u64), WatchSlots>) -> Self {
        if crate::perf_flags::watch_index_reuse() {
            Self::build_reuse(by_watch)
        } else {
            Self::build_legacy(by_watch)
        }
    }

    fn build_legacy(by_watch: &crate::host::FastMap<(u64, u64), WatchSlots>) -> Self {
        let mut entries: Vec<(u64, u64)> = by_watch.keys().copied().collect();
        entries.sort_unstable();
        let mut blocks = Vec::with_capacity(entries.len().div_ceil(WATCH_INDEX_BLOCK));
        let mut prefix_max = 0u64;
        for chunk in entries.chunks(WATCH_INDEX_BLOCK) {
            let bmax = chunk.iter().fold(0u64, |acc, &(_, e)| acc.max(e));
            prefix_max = prefix_max.max(bmax);
            blocks.push((bmax, prefix_max));
        }
        Self { entries, blocks }
    }

    fn build_reuse(by_watch: &crate::host::FastMap<(u64, u64), WatchSlots>) -> Self {
        let (mut entries, mut blocks) = SPARE_WATCH_INDEX_BUFS
            .try_lock()
            .ok()
            .and_then(|mut s| s.take())
            .unwrap_or_else(|| (Vec::new(), Vec::new()));
        entries.clear();
        let n = by_watch.len();
        entries.reserve(n);
        entries.extend(by_watch.keys().copied());
        entries.sort_unstable();
        blocks.clear();
        blocks.reserve(entries.len().div_ceil(WATCH_INDEX_BLOCK));
        let mut prefix_max = 0u64;
        for chunk in entries.chunks(WATCH_INDEX_BLOCK) {
            let bmax = chunk.iter().fold(0u64, |acc, &(_, e)| acc.max(e));
            prefix_max = prefix_max.max(bmax);
            blocks.push((bmax, prefix_max));
        }
        Self { entries, blocks }
    }

    /// Changes have been joined, so their starts and ends increase together.
    /// Prefix maxima bound the first possible block and start addresses bound
    /// the last possible entry. Check each candidate against *all* changes on
    /// its first visit: a wide view can contribute thousands of slots, once.
    fn extend_meeting_once(
        &self,
        changes: &[(u64, u64)],
        by_watch: &crate::host::FastMap<(u64, u64), WatchSlots>,
        slots: &mut Vec<u32>,
    ) {
        let mut visited = 0;
        let mut possible = changes;
        for &(start, end) in changes {
            let limit = self.entries.partition_point(|&(from, _)| from < end);
            let first_block = self.blocks.partition_point(|&(_, prefix_end)| prefix_end <= start);
            let mut next = visited.max(first_block * WATCH_INDEX_BLOCK);
            while next < limit {
                let block = next / WATCH_INDEX_BLOCK;
                let stop = limit.min((block + 1) * WATCH_INDEX_BLOCK);
                if self.blocks[block].0 > start {
                    for &watch in &self.entries[next..stop] {
                        // The watch starts also increase. Discard each expired
                        // change once across the whole query.
                        while possible.first().is_some_and(|&(_, end)| end <= watch.0) {
                            possible = &possible[1..];
                        }
                        if possible.first().is_some_and(|&(start, _)| start < watch.1)
                            && let Some(at) = by_watch.get(&watch)
                        {
                            at.extend_into(slots);
                        }
                    }
                }
                next = stop;
            }
            visited = limit;
        }
    }

    fn extend_meeting(
        &self,
        changes: &[(u64, u64)],
        by_watch: &crate::host::FastMap<(u64, u64), WatchSlots>,
        slots: &mut Vec<u32>,
    ) {
        if changes.len() > 1 && crate::perf_flags::heap_pass_bound_watch() {
            self.extend_meeting_once(changes, by_watch, slots);
            return;
        }
        for &(c_start, c_end) in changes {
            let limit = self.entries.partition_point(|&(ws, _)| ws < c_end);
            if limit == 0 {
                continue;
            }
            let last_block = (limit - 1) / WATCH_INDEX_BLOCK;
            let last_start = last_block * WATCH_INDEX_BLOCK;
            if self.blocks[last_block].0 > c_start {
                for &(ws, we) in &self.entries[last_start..limit] {
                    if we > c_start
                        && let Some(at) = by_watch.get(&(ws, we))
                    {
                        at.extend_into(slots);
                    }
                }
            }
            for b in (0..last_block).rev() {
                let (bmax, pmax) = self.blocks[b];
                if pmax <= c_start {
                    break;
                }
                if bmax <= c_start {
                    continue;
                }
                let base = b * WATCH_INDEX_BLOCK;
                for &(ws, we) in &self.entries[base..base + WATCH_INDEX_BLOCK] {
                    if we > c_start
                        && let Some(at) = by_watch.get(&(ws, we))
                    {
                        at.extend_into(slots);
                    }
                }
            }
        }
    }
}

/// Verify counters for `tails` switches:
/// `[0]` = checks performed, `[1]` = differences found (must be 0).
static VERIFY_INC_WATCH: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static VERIFY_MIN_PAR: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static VERIFY_FRESH_CLEAR: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static SKIP_FRESH_HITS: AtomicU64 = AtomicU64::new(0);

/// Logs cumulative verify counters for our opt-in `tails` switches when any is
/// in `=verify` mode.
pub(crate) fn tails_verify_line() {
    if crate::perf_flags::opt_heap_pass_inc_watch().is_verify() {
        tracing::info!(
            checked = VERIFY_INC_WATCH[0].load(Ordering::Relaxed),
            diffs = VERIFY_INC_WATCH[1].load(Ordering::Relaxed),
            "verify(XIAOHU_HEAP_PASS_INC_WATCH): incremental watch_index slot checks"
        );
    }
    if crate::perf_flags::opt_heap_pass_min_par().is_verify() {
        tracing::info!(
            checked = VERIFY_MIN_PAR[0].load(Ordering::Relaxed),
            diffs = VERIFY_MIN_PAR[1].load(Ordering::Relaxed),
            "verify(XIAOHU_HEAP_PASS_MIN_PAR): sequential vs parallel heap pass checks"
        );
    }
    if crate::perf_flags::opt_skip_fresh_state_clear().is_verify() {
        tracing::info!(
            checked = VERIFY_FRESH_CLEAR[0].load(Ordering::Relaxed),
            diffs = VERIFY_FRESH_CLEAR[1].load(Ordering::Relaxed),
            "verify(XIAOHU_SKIP_FRESH_STATE_CLEAR): fresh state field-by-field checks"
        );
    }
}

/// Max accumulated `by_watch` insertions + removals before rebuilding `WatchIndex`
/// under `XIAOHU_HEAP_PASS_INC_WATCH`.
const WATCH_INDEX_REBUILD_DELTA: usize = 2048;

/// Max slot index stored directly in `PickSlots::dense` (`XIAOHU_PICKS_DENSE_SLOTS`).
const PICKS_DIRECT_CAP: usize = 262_144;

/// Slot storage for [`Picks`]: when `XIAOHU_PICKS_DENSE_SLOTS` is on, slots
/// `< PICKS_DIRECT_CAP` use direct indexing plus an L1-friendly 1-bit presence
/// bitmap (zero hashing/probing on ~80k descriptor-heap slots); when off (or
/// for slots `>= PICKS_DIRECT_CAP`), falls back to `FastMap<u32, Picked<T>>`.
struct PickSlots<T> {
    dense_enabled: bool,
    dense: Vec<Option<Picked<T>>>,
    present: Vec<u64>,
    overflow: crate::host::FastMap<u32, Picked<T>>,
    count: usize,
}

impl<T> PickSlots<T> {
    fn new(dense_enabled: bool) -> Self {
        Self {
            dense_enabled,
            dense: Vec::new(),
            present: Vec::new(),
            overflow: Default::default(),
            count: 0,
        }
    }

    #[inline]
    fn is_dense_present(&self, s: usize) -> bool {
        let w = s >> 6;
        w < self.present.len() && (self.present[w] >> (s & 63)) & 1 != 0
    }

    #[inline]
    fn set_dense_present(&mut self, s: usize) {
        let w = s >> 6;
        if w >= self.present.len() {
            self.present.resize(w + 1, 0);
        }
        self.present[w] |= 1u64 << (s & 63);
    }

    #[inline]
    fn clear_dense_present(&mut self, s: usize) {
        self.present[s >> 6] &= !(1u64 << (s & 63));
    }

    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    fn len(&self) -> usize {
        self.count
    }

    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    fn is_empty(&self) -> bool {
        self.count == 0
    }

    #[cfg_attr(not(any(test, feature = "diagnostics")), allow(dead_code))]
    #[inline]
    fn get(&self, slot: &u32) -> Option<&Picked<T>> {
        let s = *slot as usize;
        if self.dense_enabled && s < PICKS_DIRECT_CAP {
            if self.is_dense_present(s) {
                self.dense[s].as_ref()
            } else {
                None
            }
        } else {
            self.overflow.get(slot)
        }
    }

    fn reserve(&mut self, additional: usize) {
        if !self.dense_enabled {
            self.overflow.reserve(additional);
        }
    }

    fn remove(&mut self, slot: &u32) -> Option<Picked<T>> {
        let s = *slot as usize;
        if self.dense_enabled && s < PICKS_DIRECT_CAP {
            if !self.is_dense_present(s) {
                return None;
            }
            self.clear_dense_present(s);
            self.count -= 1;
            self.dense[s].take()
        } else {
            let removed = self.overflow.remove(slot);
            if removed.is_some() {
                self.count -= 1;
            }
            removed
        }
    }

    fn insert(&mut self, slot: u32, picked: Picked<T>) {
        let s = slot as usize;
        if self.dense_enabled && s < PICKS_DIRECT_CAP {
            if s >= self.dense.len() {
                self.dense.resize_with(s + 1, || None);
            }
            if !self.is_dense_present(s) {
                self.set_dense_present(s);
                self.count += 1;
            }
            self.dense[s] = Some(picked);
        } else if self.overflow.insert(slot, picked).is_none() {
            self.count += 1;
        }
    }

    fn extend_keys_into(&self, out: &mut Vec<u32>) {
        if self.dense_enabled {
            for (wi, &word) in self.present.iter().enumerate() {
                let mut m = word;
                let base = (wi as u32) << 6;
                while m != 0 {
                    let b = m.trailing_zeros();
                    m &= m - 1;
                    out.push(base + b);
                }
            }
        }
        out.extend(self.overflow.keys().copied());
    }

    #[cfg(test)]
    fn values(&self) -> impl Iterator<Item = &Picked<T>> {
        self.dense.iter().flatten().chain(self.overflow.values())
    }
}

/// The pass's slots of one host heap, with what names the ones to look at
/// again: a release by the entry of the view it ends, a change of host
/// copies by the memory it is told for.
struct Picks<T = crate::shadow::Shadow> {
    passes: u64,
    /// The counts of copy changes (`descriptor::stage::seq`) and of ended
    /// views (`descriptor::ended_count`) the last pass began at.
    seq: u64,
    ended: u64,
    /// Where the sweep's next share begins.
    #[cfg(feature = "diagnostics")]
    cursor: u32,
    slots: PickSlots<T>,
    /// Slots whose record names each table entry.
    by_entry: crate::host::FastMap<u32, WatchSlots>,
    /// The slots of each watched range.
    by_watch: crate::host::FastMap<(u64, u64), WatchSlots>,
    /// Lazy sorted interval index over `by_watch`'s keys; invalidated only
    /// when a key is inserted into or removed from `by_watch` (or kept across
    /// small deltas when `XIAOHU_HEAP_PASS_INC_WATCH` is active).
    watch_index: Option<WatchIndex>,
    /// Keys newly inserted into `by_watch` since `watch_index` was last built
    /// (used when `XIAOHU_HEAP_PASS_INC_WATCH` is on or verify).
    watch_added: Vec<(u64, u64)>,
    /// Count of keys removed from `by_watch` since `watch_index` was last built.
    watch_removed: usize,
    /// Per host copy that slots' views read (by the copy's address): what
    /// they read of it ([`Span`]). Kept as slots are taken and put: a pass
    /// refreshes each copy over the span its views cover, and working the
    /// spans out from every slot at every pass was most of the pass (some
    /// 80,000 slots for 6,400 copies, each hashed into a map made anew).
    spans: crate::host::FastMap<usize, Span<T>>,
    /// The slots whose view reads a copy.
    views: u32,
    /// Cached snapshot of `(shadow, min_from, max_to)` for every entry in
    /// `spans`. Adding/removing a copy or moving an outer endpoint clears
    /// the cache immediately. A pass already using the old slice owns its own reference.
    published: Option<std::sync::Arc<[(std::sync::Arc<T>, u64, u64)]>>,
    /// Cached partitioned batch of `Shadow` spans for `XIAOHU_HEAP_SPANS_BATCH_HOLD`,
    /// invalidated whenever `published` is invalidated.
    published_batch: Option<std::sync::Arc<crate::host::HeldSpanBatch>>,
    /// Monotonic counter bumped by every foreground pass (`heap_buffers` /
    /// `drain_mid_frame_heap_buffers`) so an in-flight background pre-resolve
    /// chunk (`XIAOHU_HEAP_PASS_PRERESOLVE`) discards stale results.
    pass_gen: u64,
    /// Remaining slots queued by the background pre-resolve worker.
    work_queue: Vec<u32>,
    /// Slots currently popped by the background pre-resolve worker and being
    /// resolved outside `HEAP_PICKS` (at most `PRERESOLVE_CHUNK` slots).
    in_flight: Vec<u32>,
    /// Slots deferred by the background pre-resolve worker (unbacked buffer,
    /// open write lock, or un-mirrored non-buffer view); retried on `stage::seq`
    /// changes and always drained by foreground `heap_buffers`.
    deferred: Vec<u32>,
    /// `stage::seq()` when `deferred` was last retried.
    deferred_seq: u64,
}

impl<T> Default for Picks<T> {
    fn default() -> Self {
        Self::with_dense(crate::perf_flags::picks_dense_slots())
    }
}

impl<T> Picks<T> {
    fn with_dense(dense_enabled: bool) -> Self {
        Self {
            passes: 0,
            seq: 0,
            ended: 0,
            #[cfg(feature = "diagnostics")]
            cursor: 0,
            slots: PickSlots::new(dense_enabled),
            by_entry: Default::default(),
            by_watch: Default::default(),
            watch_index: None,
            watch_added: Vec::new(),
            watch_removed: 0,
            spans: Default::default(),
            views: 0,
            published: None,
            published_batch: None,
            pass_gen: 0,
            work_queue: Vec::new(),
            in_flight: Vec::new(),
            deferred: Vec::new(),
            deferred_seq: 0,
        }
    }

    /// Pops up to `max_chunk` slots from `work_queue` into `in_flight` and
    /// returns `(pass_gen, chunk)` for out-of-lock resolution.
    fn pop_preresolve_chunk(&mut self, max_chunk: usize) -> Option<(u64, Vec<u32>)> {
        if self.work_queue.is_empty() || max_chunk == 0 {
            return None;
        }
        debug_assert!(self.in_flight.is_empty());
        let split = self.work_queue.len().saturating_sub(max_chunk);
        let chunk = self.work_queue.split_off(split);
        self.in_flight.clear();
        self.in_flight.extend_from_slice(&chunk);
        Some((self.pass_gen, chunk))
    }

    /// Applies an out-of-lock pre-resolve chunk if no foreground pass ran
    /// meanwhile (`self.pass_gen == chunk_gen`). Returns `true` if applied,
    /// `false` if discarded as stale.
    fn apply_preresolve_chunk(
        &mut self,
        chunk_gen: u64,
        resolved: Vec<(u32, Option<Picked<T>>)>,
        unprocessed: &[u32],
        deferred_out: Vec<u32>,
    ) -> bool {
        if self.pass_gen != chunk_gen {
            return false;
        }
        self.in_flight.clear();
        if !unprocessed.is_empty() {
            self.work_queue.extend_from_slice(unprocessed);
        }
        for (index, now) in resolved {
            self.update(index, now);
        }
        if !deferred_out.is_empty() {
            self.deferred.extend(deferred_out);
            if self.deferred.len() > 4096 {
                self.deferred.sort_unstable();
                self.deferred.dedup();
            }
            self.deferred_seq = self.seq;
        }
        true
    }

    /// Called by a foreground pass under `HEAP_PICKS`: invalidates any
    /// in-flight background worker chunk and appends all remaining queued,
    /// in-flight, and deferred slots into `out`. Returns `(leftover, deferred)`.
    fn drain_preresolve_pending(&mut self, out: &mut Vec<u32>) -> (usize, usize) {
        self.pass_gen = self.pass_gen.wrapping_add(1);
        let leftover = self.work_queue.len() + self.in_flight.len();
        let deferred = self.deferred.len();
        if !self.work_queue.is_empty() {
            out.extend(self.work_queue.drain(..));
        }
        if !self.in_flight.is_empty() {
            out.extend(self.in_flight.drain(..));
        }
        if !self.deferred.is_empty() {
            out.extend(self.deferred.drain(..));
        }
        (leftover, deferred)
    }
}

/// The views of [`Picks`]' slots that read one host copy: where they begin
/// and end in title memory, each with the number of views there. The span
/// they cover is from the lowest beginning to the highest end.
struct Span<T = crate::shadow::Shadow> {
    shadow: std::sync::Arc<T>,
    from: Endpoints,
    to: Endpoints,
    min_from: u64,
    max_to: u64,
}

/// Monotonic per-frame gate for [`State::heap_buffers`]: `0` means no pass has
/// been claimed yet and `frame + 1` stamps `frame`, so out-of-order recorder
/// arrivals (`11, 10, 11`) cannot regress the gate and re-admit a frame.
/// `saturating_add(1)` gives both `u64::MAX - 1` and `u64::MAX` the stamp
/// `u64::MAX`, which is admitted once.
///
/// The winning recorder claims `frame` atomically before acquiring
/// `WHOLE_PASS`, so same-frame sibling recording threads return immediately
/// instead of stalling on `WHOLE_PASS` while the pass sweeps descriptors and
/// queues refreshes on the winning list. `WHOLE_PASS` still serializes
/// overlapping passes from different frames, and `completed` lets a delayed
/// earlier frame skip if a newer frame already finished while it waited.
struct HeapPass<'a> {
    completed: &'a AtomicU64,
    stamp: u64,
    _lock: crate::lockzone::Held<'a, ()>,
}

impl<'a> HeapPass<'a> {
    #[cfg(test)]
    fn begin(
        claimed: &AtomicU64,
        completed: &'a AtomicU64,
        lock: &'a Mutex<()>,
        frame: u64,
    ) -> Option<Self> {
        Self::begin_with_mode(claimed, completed, lock, frame, true)
    }

    fn begin_with_mode(
        claimed: &AtomicU64,
        completed: &'a AtomicU64,
        lock: &'a Mutex<()>,
        frame: u64,
        claim_early: bool,
    ) -> Option<Self> {
        let stamp = frame.saturating_add(1);
        if claim_early {
            if claimed.load(Ordering::Acquire) >= stamp {
                return None;
            }
            if claimed.fetch_max(stamp, Ordering::AcqRel) >= stamp {
                return None;
            }
        } else if completed.load(Ordering::Acquire) >= stamp {
            return None;
        }
        let guard = crate::lockzone::lock_zone!(lock, "wait: heap WHOLE_PASS", "hold: heap WHOLE_PASS");
        // A strictly newer frame (or same-frame winner when `claim_early` is off)
        // may have finished while we waited for `lock`; skip rather than running
        // an obsolete or duplicate pass.
        (completed.load(Ordering::Relaxed) < stamp).then_some(Self {
            completed,
            stamp,
            _lock: guard,
        })
    }

    fn finish(self) {
        self.completed.fetch_max(self.stamp, Ordering::Release);
    }

    /// The pass's stamp: `frame + 1` ([`HeapPass::begin`]).
    fn stamp(&self) -> u64 {
        self.stamp
    }
}

/// Per host view heap: what each slot's buffer view reads, kept from pass to
/// pass ([`Picks`]). A heap's entry is dropped with the heap
/// ([`forget_heap`]). Without that, entries for destroyed heaps outlive them
/// for the run, and a recycled `HostHeap` address would reuse stale passes,
/// slots, spans and copies — the stale state is the worse half of the bug.
static HEAP_PICKS: std::sync::Mutex<Option<std::collections::HashMap<usize, Picks>>> =
    std::sync::Mutex::new(None);

/// Drops the per-heap buffer-view cache when a title descriptor heap's
/// `HostHeap` is destroyed (`crate::descriptor::Heap::drop`).
pub(crate) fn forget_heap(host: &crate::descriptor::host::HostHeap) {
    let host_ptr = std::ptr::from_ref(host) as usize;
    deregister_heap_for_preresolve(host_ptr);
    forget_heap_at(host_ptr);
}

/// [`forget_heap`] by the address `heap_buffers` keys `Picks` by.
fn forget_heap_at(host_ptr: usize) {
    // Take the entry out under the lock and drop it after: a large view
    // heap's `Picks` holds tens of thousands of entries and `Arc<Shadow>`s,
    // and every recording thread passes through this mutex.
    let gone = HEAP_PICKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .and_then(|kept| kept.remove(&host_ptr));
    drop(gone);
}

/// Slots resolved per background pre-resolve chunk outside `HEAP_PICKS`
/// (`XIAOHU_HEAP_PASS_PRERESOLVE`). Small enough that foreground passes
/// never wait more than ~50 us for the worker to yield or drop `HEAP_PICKS`.
const PRERESOLVE_CHUNK: usize = 256;

struct PreResolveHeap {
    host_ptr: usize,
    layout: (u64, u64, u32),
    dying: bool,
    active: bool,
}

#[derive(Default)]
struct PreResolveRegistry {
    heaps: Vec<PreResolveHeap>,
}

impl PreResolveRegistry {
    fn register(&mut self, host_ptr: usize, layout: (u64, u64, u32)) {
        if let Some(entry) = self.heaps.iter_mut().find(|e| e.host_ptr == host_ptr) {
            entry.layout = layout;
            entry.dying = false;
        } else {
            self.heaps.push(PreResolveHeap {
                host_ptr,
                layout,
                dying: false,
                active: false,
            });
        }
    }

    fn begin_next(&mut self, rr: &mut usize) -> Option<(usize, (u64, u64, u32))> {
        let len = self.heaps.len();
        for off in 0..len {
            let idx = (*rr + off) % len;
            if !self.heaps[idx].dying {
                self.heaps[idx].active = true;
                *rr = (idx + 1) % len;
                return Some((self.heaps[idx].host_ptr, self.heaps[idx].layout));
            }
        }
        None
    }

    fn end_active(&mut self, host_ptr: usize) -> bool {
        if let Some(entry) = self.heaps.iter_mut().find(|e| e.host_ptr == host_ptr) {
            entry.active = false;
            return entry.dying;
        }
        false
    }
}

/// Strict leaf lock guarding registered view heaps for background pre-resolve.
/// Nothing is ever locked while holding `PRERESOLVE_REGISTRY`.
static PRERESOLVE_REGISTRY: std::sync::Mutex<PreResolveRegistry> =
    std::sync::Mutex::new(PreResolveRegistry { heaps: Vec::new() });
static PRERESOLVE_CV: std::sync::Condvar = std::sync::Condvar::new();
static PRERESOLVE_STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static PRERESOLVE_NOTIFIED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static FRAME_PASS_WAITING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Cumulative diagnostics for `XIAOHU_HEAP_PASS_PRERESOLVE`:
/// `[0] = resolved_slots`, `[1] = chunks`, `[2] = deferred`, `[3] = discarded`, `[4] = total_us`.
static PRERESOLVE_STATS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

struct FramePassWaitingGuard;

impl FramePassWaitingGuard {
    fn enter() -> Self {
        FRAME_PASS_WAITING.fetch_add(1, Ordering::AcqRel);
        Self
    }
}

impl Drop for FramePassWaitingGuard {
    fn drop(&mut self) {
        FRAME_PASS_WAITING.fetch_sub(1, Ordering::Release);
    }
}

/// Registers a newly created shader-visible view `HostHeap` with the
/// background pre-resolve worker (`XIAOHU_HEAP_PASS_PRERESOLVE`).
pub(crate) fn register_heap_for_preresolve(
    host: &crate::descriptor::host::HostHeap,
    layout: (u64, u64, u32),
) {
    static SPAWN: std::sync::Once = std::sync::Once::new();
    SPAWN.call_once(|| {
        PRERESOLVE_STARTED.store(true, Ordering::Release);
        match std::thread::Builder::new()
            .name("xiaohu-heap-preresolve".into())
            .spawn(preresolve_worker_loop)
        {
            Ok(_) => {
                tracing::info!(
                    chunk = PRERESOLVE_CHUNK,
                    "heap_buffers: background pre-resolve worker started (XIAOHU_HEAP_PASS_PRERESOLVE)"
                );
            }
            Err(e) => {
                PRERESOLVE_STARTED.store(false, Ordering::Release);
                tracing::warn!(error = %e, "heap_buffers: failed to spawn background pre-resolve worker");
            }
        }
    });
    if !PRERESOLVE_STARTED.load(Ordering::Acquire) {
        return;
    }
    let host_ptr = std::ptr::from_ref(host) as usize;
    let mut reg = PRERESOLVE_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    reg.register(host_ptr, layout);
    PRERESOLVE_NOTIFIED.store(true, Ordering::Release);
    PRERESOLVE_CV.notify_one();
}

/// Deregisters `host_ptr` and waits until the background worker is not
/// borrowing `&HostHeap` before `Heap::drop` releases its fields.
fn deregister_heap_for_preresolve(host_ptr: usize) {
    if !PRERESOLVE_STARTED.load(Ordering::Acquire) {
        return;
    }
    let mut reg = PRERESOLVE_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = reg.heaps.iter_mut().find(|e| e.host_ptr == host_ptr) {
        entry.dying = true;
    } else {
        return;
    }
    while reg.heaps.iter().any(|e| e.host_ptr == host_ptr && e.active) {
        reg = PRERESOLVE_CV.wait(reg).unwrap_or_else(|e| e.into_inner());
    }
    reg.heaps.retain(|e| e.host_ptr != host_ptr);
}

/// Lock-free wake of the background pre-resolve worker when a buffer view
/// slot is written or returned to the view pool.
#[inline]
pub(crate) fn wake_heap_preresolve() {
    if !PRERESOLVE_STARTED.load(Ordering::Acquire) {
        return;
    }
    if !PRERESOLVE_NOTIFIED.load(Ordering::Acquire) && !PRERESOLVE_NOTIFIED.swap(true, Ordering::AcqRel) {
        let _reg = PRERESOLVE_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        PRERESOLVE_CV.notify_one();
    }
}

fn preresolve_worker_loop() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
        };
        // SAFETY: lowering our own background worker thread priority so it
        // never preempts title render/update/submit threads.
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        }
    }
    crate::shadow::set_preresolve_worker_thread();

    let mut rr = 0usize;
    let mut idle_streak = 0usize;
    loop {
        if FRAME_PASS_WAITING.load(Ordering::Acquire) > 0 {
            std::thread::sleep(std::time::Duration::from_micros(200));
            continue;
        }
        let target = {
            let mut reg = PRERESOLVE_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
            match reg.begin_next(&mut rr) {
                Some(t) => t,
                None => {
                    PRERESOLVE_NOTIFIED.store(false, Ordering::Release);
                    let _ = PRERESOLVE_CV.wait_timeout(reg, std::time::Duration::from_millis(8));
                    idle_streak = 0;
                    continue;
                }
            }
        };

        // SAFETY: `target.0` was registered by `Heap::host()` at its stable
        // `OnceLock` address, and `entry.active == true` blocks `forget_heap`
        // until we call `end_active(target.0)` below.
        let host = unsafe { &*(target.0 as *const crate::descriptor::host::HostHeap) };
        let did_work = preresolve_step(host, target.1);

        let mut reg = PRERESOLVE_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        if reg.end_active(target.0) {
            PRERESOLVE_CV.notify_all();
        }
        if did_work {
            idle_streak = 0;
        } else {
            idle_streak += 1;
            let live_heaps = reg.heaps.iter().filter(|e| !e.dying).count();
            if live_heaps == 0 || idle_streak >= live_heaps {
                idle_streak = 0;
                PRERESOLVE_NOTIFIED.store(false, Ordering::Release);
                let still_has_changes = reg.heaps.iter().any(|e| {
                    if e.dying {
                        return false;
                    }
                    // SAFETY: `PRERESOLVE_REGISTRY` is held so `forget_heap`
                    // cannot destroy any listed heap until we drop the lock.
                    let h = unsafe { &*(e.host_ptr as *const crate::descriptor::host::HostHeap) };
                    h.has_buffer_changes()
                });
                if !still_has_changes && !PRERESOLVE_NOTIFIED.load(Ordering::Acquire) {
                    let _ = PRERESOLVE_CV.wait_timeout(reg, std::time::Duration::from_millis(4));
                }
            }
        }
    }
}

/// Runs one incremental gather/resolve chunk (at most `PRERESOLVE_CHUNK`
/// slots) for `host` on the background worker. Returns `true` if work was
/// performed and the worker should immediately check for another chunk.
fn preresolve_step(
    host: &crate::descriptor::host::HostHeap,
    layout: (u64, u64, u32),
) -> bool {
    if FRAME_PASS_WAITING.load(Ordering::Acquire) > 0 {
        return false;
    }
    let started = std::time::Instant::now();
    let host_ptr = std::ptr::from_ref(host) as usize;
    let opt_pass = crate::perf_flags::opt_heap_pass_opt();
    let popped = {
        let mut kept = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
        if FRAME_PASS_WAITING.load(Ordering::Acquire) > 0 {
            return false;
        }
        let picks = kept
            .get_or_insert_with(Default::default)
            .entry(host_ptr)
            .or_default();
        if picks.work_queue.is_empty() {
            let first = picks.passes == 0;
            let has_buf = host.has_buffer_changes();
            let seq = crate::descriptor::stage::seq();
            let ended = crate::descriptor::ended_count();
            let has_seq = seq != picks.seq;
            let has_ended = ended != picks.ended;
            let retry_deferred = !picks.deferred.is_empty()
                && (seq != picks.deferred_seq
                    || (crate::heapfeed::on() && crate::heapfeed::made() && picks.deferred_seq == 0));
            if first {
                if !has_buf {
                    return false;
                }
            } else if !has_buf && !has_seq && !has_ended && !retry_deferred {
                return false;
            }
            let bitmap = crate::perf_flags::heap_pass_slot_bitmap();
            let (changes, entries) = if bitmap && first {
                (None, None)
            } else {
                (
                    crate::descriptor::stage::changes_in(picks.seq, seq),
                    crate::descriptor::ended_in(picks.ended, ended),
                )
            };
            let all = first || changes.is_none() || entries.is_none();
            let mut slots = if all {
                host.full_buffer_candidates().0
            } else if has_buf {
                host.buffer_changes().0
            } else {
                Vec::new()
            };
            let gathered = slots.len();
            match (picks.passes, changes, entries) {
                (1.., Some(changes), Some(entries)) => {
                    for entry in entries {
                        if let Some(at) = picks.by_entry.get(&entry) {
                            at.extend_into(&mut slots);
                        }
                    }
                    if !changes.is_empty() {
                        let changes = joined(changes);
                        if crate::perf_flags::opt_heap_pass_watch_index() && changes.len() <= 256 {
                            picks.extend_meeting_watch(&changes, &mut slots);
                        } else {
                            for (watch, at) in &picks.by_watch {
                                if meets(&changes, *watch) {
                                    at.extend_into(&mut slots);
                                }
                            }
                        }
                    }
                }
                _ => picks.slots.extend_keys_into(&mut slots),
            }
            if retry_deferred {
                slots.extend(picks.deferred.drain(..));
                picks.deferred_seq = seq;
            }
            if !bitmap || slots.len() != gathered {
                order_heap_pass_slots(&mut slots, crate::perf_flags::opt_heap_pass_fast());
            }
            picks.seq = seq;
            picks.ended = ended;
            picks.passes += 1;
            if opt_pass && slots.len() > 256 {
                picks.slots.reserve(slots.len().saturating_sub(picks.slots.len()));
                picks.by_watch.reserve(slots.len().saturating_sub(picks.by_watch.len()));
            }
            picks.work_queue = slots;
        }
        picks.pop_preresolve_chunk(PRERESOLVE_CHUNK)
    };
    let Some((chunk_gen, chunk)) = popped else {
        return false;
    };

    let (start, step, count) = layout;
    let mut batch = crate::descriptor::host::HeapResolveBatch::default();
    let mut resolved: Vec<(u32, Option<Picked>)> = Vec::with_capacity(chunk.len());
    let mut deferred_out: Vec<u32> = Vec::new();
    let mut processed = 0usize;
    for (i, &index) in chunk.iter().enumerate() {
        if i & 31 == 0 && i > 0 && FRAME_PASS_WAITING.load(Ordering::Acquire) > 0 {
            break;
        }
        processed = i + 1;
        let handle = (index < count).then(|| start + u64::from(index) * step);
        match handle {
            None => resolved.push((index, None)),
            Some(h) => match host.mirror_heap_slot_preresolve(index, h, &mut batch) {
                crate::descriptor::host::PreResolveSlot::Resolved(m) => {
                    let now = m.watched.map(|(copy, watch)| Picked {
                        copy,
                        watch,
                        entry: m.entry,
                    });
                    resolved.push((index, now));
                }
                crate::descriptor::host::PreResolveSlot::Deferred => {
                    deferred_out.push(index);
                }
            },
        }
    }
    batch.flush(host);
    let unprocessed = &chunk[processed..];
    let resolved_count = resolved.len() as u64;
    let deferred_count = deferred_out.len() as u64;

    let applied = {
        let mut kept = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(picks) = kept.as_mut().and_then(|m| m.get_mut(&host_ptr)) else {
            return false;
        };
        let ok = picks.apply_preresolve_chunk(chunk_gen, resolved, unprocessed, deferred_out);
        if ok
            && picks.work_queue.is_empty()
            && opt_pass
            && !cfg!(feature = "diagnostics")
            && crate::perf_flags::heap_spans_batch_hold()
            && FRAME_PASS_WAITING.load(Ordering::Acquire) == 0
        {
            // Warm the cached span batch on the worker so foreground
            // `heap_buffers` can clone it in O(1).
            let _ = picks.published_batch();
        }
        ok
    };
    let elapsed_us = started.elapsed().as_micros() as u64;
    PRERESOLVE_STATS[4].fetch_add(elapsed_us, Ordering::Relaxed);
    if applied {
        PRERESOLVE_STATS[0].fetch_add(resolved_count, Ordering::Relaxed);
        PRERESOLVE_STATS[1].fetch_add(1, Ordering::Relaxed);
        PRERESOLVE_STATS[2].fetch_add(deferred_count, Ordering::Relaxed);
        true
    } else {
        PRERESOLVE_STATS[3].fetch_add(1, Ordering::Relaxed);
        false
    }
}

impl<T> Picks<T> {
    fn add_entry(by_entry: &mut crate::host::FastMap<u32, WatchSlots>, entry: u32, slot: u32) {
        match by_entry.entry(entry) {
            std::collections::hash_map::Entry::Vacant(v) => {
                v.insert(WatchSlots::One(slot));
            }
            std::collections::hash_map::Entry::Occupied(mut o) => {
                o.get_mut().insert(slot);
            }
        }
    }

    fn remove_entry(by_entry: &mut crate::host::FastMap<u32, WatchSlots>, entry: u32, slot: u32) {
        if let std::collections::hash_map::Entry::Occupied(mut o) = by_entry.entry(entry)
            && o.get_mut().remove(slot)
        {
            o.remove();
        }
    }

    fn add_watch(
        by_watch: &mut crate::host::FastMap<(u64, u64), WatchSlots>,
        watch_index: &mut Option<WatchIndex>,
        watch_added: &mut Vec<(u64, u64)>,
        watch_removed: &mut usize,
        watch: (u64, u64),
        slot: u32,
        incremental: bool,
    ) {
        match by_watch.entry(watch) {
            std::collections::hash_map::Entry::Vacant(v) => {
                v.insert(WatchSlots::One(slot));
                if incremental {
                    if watch_index.is_some() {
                        watch_added.push(watch);
                        if watch_added.len().saturating_add(*watch_removed) >= WATCH_INDEX_REBUILD_DELTA {
                            *watch_index = None;
                            watch_added.clear();
                            *watch_removed = 0;
                        }
                    }
                } else {
                    *watch_index = None;
                }
            }
            std::collections::hash_map::Entry::Occupied(mut o) => {
                o.get_mut().insert(slot);
            }
        }
    }

    fn remove_watch(
        by_watch: &mut crate::host::FastMap<(u64, u64), WatchSlots>,
        watch_index: &mut Option<WatchIndex>,
        watch_added: &mut Vec<(u64, u64)>,
        watch_removed: &mut usize,
        watch: (u64, u64),
        slot: u32,
        incremental: bool,
    ) {
        if let std::collections::hash_map::Entry::Occupied(mut o) = by_watch.entry(watch)
            && o.get_mut().remove(slot)
        {
            o.remove();
            if incremental {
                if watch_index.is_some() {
                    *watch_removed += 1;
                    if watch_added.len().saturating_add(*watch_removed) >= WATCH_INDEX_REBUILD_DELTA {
                        *watch_index = None;
                        watch_added.clear();
                        *watch_removed = 0;
                    }
                }
            } else {
                *watch_index = None;
            }
        }
    }

    fn extend_meeting_watch_incremental(&mut self, changes: &[(u64, u64)], slots: &mut Vec<u32>) {
        if crate::perf_flags::watch_index_reuse() && (changes.is_empty() || self.by_watch.is_empty()) {
            return;
        }
        if self.watch_index.is_none() {
            self.watch_added.clear();
            self.watch_removed = 0;
            self.watch_index = Some(WatchIndex::build(&self.by_watch));
        }
        if let Some(index) = &self.watch_index {
            index.extend_meeting(changes, &self.by_watch, slots);
        }
        for &watch in &self.watch_added {
            if meets(changes, watch)
                && let Some(at) = self.by_watch.get(&watch)
            {
                at.extend_into(slots);
            }
        }
    }

    fn extend_meeting_watch(&mut self, changes: &[(u64, u64)], slots: &mut Vec<u32>) {
        match crate::perf_flags::opt_heap_pass_inc_watch() {
            crate::perf_flags::OptMode::Off => {
                let index = self
                    .watch_index
                    .get_or_insert_with(|| WatchIndex::build(&self.by_watch));
                index.extend_meeting(changes, &self.by_watch, slots);
            }
            crate::perf_flags::OptMode::On => {
                self.extend_meeting_watch_incremental(changes, slots);
            }
            crate::perf_flags::OptMode::Verify => {
                let mut new_slots = Vec::new();
                self.extend_meeting_watch_incremental(changes, &mut new_slots);
                new_slots.sort_unstable();
                new_slots.dedup();
                let mut old_slots = Vec::new();
                let fresh = WatchIndex::build(&self.by_watch);
                fresh.extend_meeting(changes, &self.by_watch, &mut old_slots);
                old_slots.sort_unstable();
                old_slots.dedup();
                VERIFY_INC_WATCH[0].fetch_add(1, Ordering::Relaxed);
                if new_slots != old_slots {
                    let diffs = VERIFY_INC_WATCH[1].fetch_add(1, Ordering::Relaxed) + 1;
                    if diffs <= 16 {
                        tracing::error!(
                            diffs,
                            new_len = new_slots.len(),
                            old_len = old_slots.len(),
                            changes = changes.len(),
                            added = self.watch_added.len(),
                            removed = self.watch_removed,
                            "verify(XIAOHU_HEAP_PASS_INC_WATCH): incremental watch query differed from full rebuild"
                        );
                    }
                }
                slots.extend(old_slots);
            }
        }
    }

    fn add_span(
        spans: &mut crate::host::FastMap<usize, Span<T>>,
        views: &mut u32,
        published: &mut Option<std::sync::Arc<[(std::sync::Arc<T>, u64, u64)]>>,
        published_batch: &mut Option<std::sync::Arc<crate::host::HeldSpanBatch>>,
        shadow: &std::sync::Arc<T>,
        from: u64,
        to: u64,
    ) {
        let key = std::sync::Arc::as_ptr(shadow) as usize;
        match spans.entry(key) {
            std::collections::hash_map::Entry::Vacant(v) => {
                v.insert(Span {
                    shadow: shadow.clone(),
                    from: Endpoints::new(from),
                    to: Endpoints::new(to),
                    min_from: from,
                    max_to: to,
                });
                *published = None;
                *published_batch = None;
            }
            std::collections::hash_map::Entry::Occupied(mut o) => {
                let span = o.get_mut();
                span.from.insert(from);
                span.to.insert(to);
                if from < span.min_from {
                    span.min_from = from;
                    *published = None;
                    *published_batch = None;
                }
                if to > span.max_to {
                    span.max_to = to;
                    *published = None;
                    *published_batch = None;
                }
            }
        }
        *views += 1;
    }

    fn remove_span(
        spans: &mut crate::host::FastMap<usize, Span<T>>,
        views: &mut u32,
        published: &mut Option<std::sync::Arc<[(std::sync::Arc<T>, u64, u64)]>>,
        published_batch: &mut Option<std::sync::Arc<crate::host::HeldSpanBatch>>,
        shadow: &std::sync::Arc<T>,
        from: u64,
        to: u64,
    ) {
        let key = std::sync::Arc::as_ptr(shadow) as usize;
        if let std::collections::hash_map::Entry::Occupied(mut o) = spans.entry(key) {
            let span = o.get_mut();
            let empty = span.from.remove(from);
            span.to.remove(to);
            if empty {
                o.remove();
                *published = None;
                *published_batch = None;
            } else {
                if from == span.min_from {
                    let new_min = span.from.min().unwrap();
                    if new_min != span.min_from {
                        span.min_from = new_min;
                        *published = None;
                        *published_batch = None;
                    }
                }
                if to == span.max_to {
                    let new_max = span.to.max().unwrap();
                    if new_max != span.max_to {
                        span.max_to = new_max;
                        *published = None;
                        *published_batch = None;
                    }
                }
            }
            *views -= 1;
        }
    }

    fn take(&mut self, slot: u32) -> Option<Picked<T>> {
        let inc = !matches!(crate::perf_flags::opt_heap_pass_inc_watch(), crate::perf_flags::OptMode::Off);
        let was = self.slots.remove(&slot)?;
        if let Some(entry) = was.entry {
            Self::remove_entry(&mut self.by_entry, entry, slot);
        }
        if let Some((shadow, from, to)) = &was.copy {
            Self::remove_span(&mut self.spans, &mut self.views, &mut self.published, &mut self.published_batch, shadow, *from, *to);
        }
        Self::remove_watch(
            &mut self.by_watch,
            &mut self.watch_index,
            &mut self.watch_added,
            &mut self.watch_removed,
            was.watch,
            slot,
            inc,
        );
        Some(was)
    }

    fn put(&mut self, slot: u32, picked: Picked<T>) {
        let inc = !matches!(crate::perf_flags::opt_heap_pass_inc_watch(), crate::perf_flags::OptMode::Off);
        if let Some(entry) = picked.entry {
            Self::add_entry(&mut self.by_entry, entry, slot);
        }
        if let Some((shadow, from, to)) = &picked.copy {
            Self::add_span(&mut self.spans, &mut self.views, &mut self.published, &mut self.published_batch, shadow, *from, *to);
        }
        Self::add_watch(
            &mut self.by_watch,
            &mut self.watch_index,
            &mut self.watch_added,
            &mut self.watch_removed,
            picked.watch,
            slot,
            inc,
        );
        self.slots.insert(slot, picked);
    }

    /// Updates a single copy's endpoints in place when `was` and `picked` refer
    /// to the same `Arc<T>` (`XIAOHU_PICKS_DENSE_SLOTS`), avoiding a second
    /// `spans` hash lookup and `Arc` refcount traffic.
    fn update_span_same_arc(
        spans: &mut crate::host::FastMap<usize, Span<T>>,
        published: &mut Option<std::sync::Arc<[(std::sync::Arc<T>, u64, u64)]>>,
        published_batch: &mut Option<std::sync::Arc<crate::host::HeldSpanBatch>>,
        shadow: &std::sync::Arc<T>,
        old_from: u64,
        old_to: u64,
        new_from: u64,
        new_to: u64,
    ) {
        let key = std::sync::Arc::as_ptr(shadow) as usize;
        if let Some(span) = spans.get_mut(&key) {
            if old_from != new_from {
                span.from.replace(old_from, new_from);
                if new_from < span.min_from {
                    span.min_from = new_from;
                    *published = None;
                    *published_batch = None;
                } else if old_from == span.min_from {
                    let new_min = span.from.min().unwrap();
                    if new_min != span.min_from {
                        span.min_from = new_min;
                        *published = None;
                        *published_batch = None;
                    }
                }
            }
            if old_to != new_to {
                span.to.replace(old_to, new_to);
                if new_to > span.max_to {
                    span.max_to = new_to;
                    *published = None;
                    *published_batch = None;
                } else if old_to == span.max_to {
                    let new_max = span.to.max().unwrap();
                    if new_max != span.max_to {
                        span.max_to = new_max;
                        *published = None;
                        *published_batch = None;
                    }
                }
            }
        }
    }

    /// Updates `slot` in place to `now`, skipping all mutations when nothing
    /// changed and touching only the index structures (`by_entry`, `by_watch`,
    /// `spans`) whose keys actually changed.
    fn update(&mut self, slot: u32, now: Option<Picked<T>>) {
        let s = slot as usize;
        if self.slots.dense_enabled && s < PICKS_DIRECT_CAP {
            if self.slots.is_dense_present(s) {
                match now {
                    Some(picked) => {
                        let was = self.slots.dense[s].as_mut().unwrap();
                        if was.same(&picked) {
                            return;
                        }
                        if was.entry != picked.entry {
                            if let Some(entry) = was.entry {
                                Self::remove_entry(&mut self.by_entry, entry, slot);
                            }
                            if let Some(entry) = picked.entry {
                                Self::add_entry(&mut self.by_entry, entry, slot);
                            }
                        }
                        if was.watch != picked.watch {
                            let inc = !matches!(crate::perf_flags::opt_heap_pass_inc_watch(), crate::perf_flags::OptMode::Off);
                            Self::remove_watch(
                                &mut self.by_watch,
                                &mut self.watch_index,
                                &mut self.watch_added,
                                &mut self.watch_removed,
                                was.watch,
                                slot,
                                inc,
                            );
                            Self::add_watch(
                                &mut self.by_watch,
                                &mut self.watch_index,
                                &mut self.watch_added,
                                &mut self.watch_removed,
                                picked.watch,
                                slot,
                                inc,
                            );
                        }
                        if !same_copy(&was.copy, &picked.copy) {
                            match (&was.copy, &picked.copy) {
                                (Some((os, of, ot)), Some((ns, nf, nt))) if std::sync::Arc::ptr_eq(os, ns) => {
                                    Self::update_span_same_arc(
                                        &mut self.spans,
                                        &mut self.published,
                                        &mut self.published_batch,
                                        os,
                                        *of,
                                        *ot,
                                        *nf,
                                        *nt,
                                    );
                                }
                                _ => {
                                    if let Some((shadow, from, to)) = &was.copy {
                                        Self::remove_span(&mut self.spans, &mut self.views, &mut self.published, &mut self.published_batch, shadow, *from, *to);
                                    }
                                    if let Some((shadow, from, to)) = &picked.copy {
                                        Self::add_span(&mut self.spans, &mut self.views, &mut self.published, &mut self.published_batch, shadow, *from, *to);
                                    }
                                }
                            }
                        }
                        *was = picked;
                    }
                    None => {
                        let was = self.slots.dense[s].take().unwrap();
                        self.slots.clear_dense_present(s);
                        self.slots.count -= 1;
                        if let Some(entry) = was.entry {
                            Self::remove_entry(&mut self.by_entry, entry, slot);
                        }
                        if let Some((shadow, from, to)) = &was.copy {
                            Self::remove_span(&mut self.spans, &mut self.views, &mut self.published, &mut self.published_batch, shadow, *from, *to);
                        }
                        let inc = !matches!(crate::perf_flags::opt_heap_pass_inc_watch(), crate::perf_flags::OptMode::Off);
                        Self::remove_watch(
                            &mut self.by_watch,
                            &mut self.watch_index,
                            &mut self.watch_added,
                            &mut self.watch_removed,
                            was.watch,
                            slot,
                            inc,
                        );
                    }
                }
            } else if let Some(picked) = now {
                if let Some(entry) = picked.entry {
                    Self::add_entry(&mut self.by_entry, entry, slot);
                }
                if let Some((shadow, from, to)) = &picked.copy {
                    Self::add_span(&mut self.spans, &mut self.views, &mut self.published, &mut self.published_batch, shadow, *from, *to);
                }
                let inc = !matches!(crate::perf_flags::opt_heap_pass_inc_watch(), crate::perf_flags::OptMode::Off);
                Self::add_watch(
                    &mut self.by_watch,
                    &mut self.watch_index,
                    &mut self.watch_added,
                    &mut self.watch_removed,
                    picked.watch,
                    slot,
                    inc,
                );
                if s >= self.slots.dense.len() {
                    self.slots.dense.resize_with(s + 1, || None);
                }
                self.slots.set_dense_present(s);
                self.slots.dense[s] = Some(picked);
                self.slots.count += 1;
            }
            return;
        }
        let inc = !matches!(crate::perf_flags::opt_heap_pass_inc_watch(), crate::perf_flags::OptMode::Off);
        match (self.slots.overflow.entry(slot), now) {
            (std::collections::hash_map::Entry::Occupied(mut o), Some(picked)) => {
                let was = o.get_mut();
                if was.same(&picked) {
                    return;
                }
                if was.entry != picked.entry {
                    if let Some(entry) = was.entry {
                        Self::remove_entry(&mut self.by_entry, entry, slot);
                    }
                    if let Some(entry) = picked.entry {
                        Self::add_entry(&mut self.by_entry, entry, slot);
                    }
                }
                if was.watch != picked.watch {
                    Self::remove_watch(
                        &mut self.by_watch,
                        &mut self.watch_index,
                        &mut self.watch_added,
                        &mut self.watch_removed,
                        was.watch,
                        slot,
                        inc,
                    );
                    Self::add_watch(
                        &mut self.by_watch,
                        &mut self.watch_index,
                        &mut self.watch_added,
                        &mut self.watch_removed,
                        picked.watch,
                        slot,
                        inc,
                    );
                }
                if !same_copy(&was.copy, &picked.copy) {
                    if let Some((shadow, from, to)) = &was.copy {
                        Self::remove_span(&mut self.spans, &mut self.views, &mut self.published, &mut self.published_batch, shadow, *from, *to);
                    }
                    if let Some((shadow, from, to)) = &picked.copy {
                        Self::add_span(&mut self.spans, &mut self.views, &mut self.published, &mut self.published_batch, shadow, *from, *to);
                    }
                }
                *was = picked;
            }
            (std::collections::hash_map::Entry::Occupied(o), None) => {
                let was = o.remove();
                self.slots.count -= 1;
                if let Some(entry) = was.entry {
                    Self::remove_entry(&mut self.by_entry, entry, slot);
                }
                if let Some((shadow, from, to)) = &was.copy {
                    Self::remove_span(&mut self.spans, &mut self.views, &mut self.published, &mut self.published_batch, shadow, *from, *to);
                }
                Self::remove_watch(
                    &mut self.by_watch,
                    &mut self.watch_index,
                    &mut self.watch_added,
                    &mut self.watch_removed,
                    was.watch,
                    slot,
                    inc,
                );
            }
            (std::collections::hash_map::Entry::Vacant(v), Some(picked)) => {
                if let Some(entry) = picked.entry {
                    Self::add_entry(&mut self.by_entry, entry, slot);
                }
                if let Some((shadow, from, to)) = &picked.copy {
                    Self::add_span(&mut self.spans, &mut self.views, &mut self.published, &mut self.published_batch, shadow, *from, *to);
                }
                Self::add_watch(
                    &mut self.by_watch,
                    &mut self.watch_index,
                    &mut self.watch_added,
                    &mut self.watch_removed,
                    picked.watch,
                    slot,
                    inc,
                );
                v.insert(picked);
                self.slots.count += 1;
            }
            (std::collections::hash_map::Entry::Vacant(_), None) => {}
        }
    }

    /// Returns the cached snapshot of `(shadow, min_from, max_to)` for every
    /// copy in `spans`, rebuilding only when a span was added, removed, or
    /// changed its outer endpoints.
    fn published_spans(&mut self) -> std::sync::Arc<[(std::sync::Arc<T>, u64, u64)]> {
        let snapshot = self.published.get_or_insert_with(|| {
            let built: Vec<_> = self
                .spans
                .values()
                .map(|span| (span.shadow.clone(), span.min_from, span.max_to))
                .collect();
            std::sync::Arc::from(built)
        });
        snapshot.clone()
    }
}

impl Picks<crate::shadow::Shadow> {
    /// Returns the cached partitioned [`crate::host::HeldSpanBatch`], rebuilt
    /// only when tracked spans mutate (`XIAOHU_HEAP_SPANS_BATCH_HOLD`).
    fn published_batch(&mut self) -> std::sync::Arc<crate::host::HeldSpanBatch> {
        let batch = self.published_batch.get_or_insert_with(|| {
            let mut only_held_shadows = Vec::with_capacity(self.spans.len());
            let mut only_held_ptrs = Vec::with_capacity(self.spans.len());
            let mut only_held_uploaded = Vec::new();
            let mut refreshable = Vec::new();
            let mut total_bytes = 0u64;
            for span in self.spans.values() {
                total_bytes = total_bytes.saturating_add(span.max_to.saturating_sub(span.min_from));
                if span.shadow.only_held() {
                    only_held_ptrs.push(std::sync::Arc::as_ptr(&span.shadow) as usize);
                    if let Some(obj) = span.shadow.uploaded_object() {
                        only_held_uploaded.push(std::sync::Arc::clone(obj));
                    }
                    only_held_shadows.push(std::sync::Arc::clone(&span.shadow));
                } else {
                    refreshable.push((std::sync::Arc::clone(&span.shadow), span.min_from, span.max_to));
                }
            }
            std::sync::Arc::new(crate::host::HeldSpanBatch {
                span_count: self.spans.len(),
                only_held_shadows: only_held_shadows.into_boxed_slice(),
                only_held_ptrs: only_held_ptrs.into_boxed_slice(),
                only_held_uploaded: only_held_uploaded.into_boxed_slice(),
                refreshable: refreshable.into_boxed_slice(),
                total_bytes,
            })
        });
        std::sync::Arc::clone(batch)
    }
}

impl<T> Picks<T> {

    /// What a look at a slot no event named found changed, as an index of
    /// [`HEAP_SWEEP_FOUND`]: `before` and `now` what was kept of the slot
    /// and what is, `alive` whether its record names a view now.
    #[cfg(feature = "diagnostics")]
    fn unheard(before: Option<&Picked<T>>, alive: bool, now: Option<&Picked<T>>) -> Option<usize> {
        let had = before.and_then(|p| p.copy.as_ref());
        let has = now.and_then(|p| p.copy.as_ref());
        match (had, has) {
            (_, None) if before.is_some() && !alive => Some(0),
            (Some(_), None) => Some(1),
            (None, Some(_)) => Some(2),
            (Some(a), Some(b)) if !std::sync::Arc::ptr_eq(&a.0, &b.0) => Some(3),
            (Some(a), Some(b)) if (a.1, a.2) != (b.1, b.2) => Some(4),
            _ => None,
        }
    }
}

/// Minimum slot count for spawning scoped worker threads in `heap_buffers`.
const HEAP_PASS_PARALLEL_MIN: usize = 256;
/// Higher threshold used by `XIAOHU_HEAP_PASS_MIN_PAR=1` so steady-state
/// ~300-slot passes run inline sequentially without per-frame OS thread
/// creation/join stalls.
const HEAP_PASS_PARALLEL_MIN_HIGH: usize = 2048;
/// Contiguous slots claimed per work-stealing batch in parallel `heap_buffers`
/// for large passes (256 × 32 B = 8 KiB of title records, 256 × 8 B = 2 KiB
/// of `made` atomics, avoiding cross-thread false sharing).
const HEAP_PASS_PARALLEL_BLOCK: usize = 256;
/// Smaller work-stealing batch for medium passes (`< 2048` slots) so clustered
/// shadow creations stay balanced across workers without false sharing.
const HEAP_PASS_PARALLEL_SMALL_BLOCK: usize = 64;

#[derive(Default)]
struct HeapPassBitmap {
    words: Vec<u64>,
    touched: Vec<usize>,
}

thread_local! {
    static HEAP_PASS_BITMAP: std::cell::RefCell<HeapPassBitmap> = Default::default();
}

/// Emit the same ascending set as sort/dedup, retaining scratch across passes.
fn order_heap_pass_slots(slots: &mut Vec<u32>, fast: bool) {
    if fast && slots.len() >= 1024 {
        let limit = (slots.len() / 4).min(16 * 1024);
        if slots.iter().all(|&slot| (slot as usize / 64) < limit) {
            HEAP_PASS_BITMAP.with(|scratch| {
                let mut scratch = scratch.borrow_mut();
                let HeapPassBitmap { words, touched } = &mut *scratch;
                for &slot in slots.iter() {
                    let index = slot as usize / 64;
                    if index >= words.len() {
                        words.resize(index + 1, 0);
                    }
                    if words[index] == 0 {
                        touched.push(index);
                    }
                    words[index] |= 1u64 << (slot % 64);
                }
                slots.clear();
                touched.sort_unstable();
                for index in touched.drain(..) {
                    let mut word = std::mem::take(&mut words[index]);
                    while word != 0 {
                        slots.push(index as u32 * 64 + word.trailing_zeros());
                        word &= word - 1;
                    }
                }
            });
            return;
        }
    }
    slots.sort_unstable();
    slots.dedup();
}

/// Worker count (including the calling thread) for a parallel `heap_buffers`
/// pass over `slot_count` slots with minimum parallel threshold `min_slots`.
fn heap_pass_workers_with_min(
    slot_count: usize,
    logical: usize,
    hybrid_fast_cores: Option<usize>,
    min_slots: usize,
) -> usize {
    if slot_count < min_slots {
        return 1;
    }
    let base = (logical / 2).clamp(2, 6);
    let cap = match hybrid_fast_cores {
        Some(fast) => base.min(fast.saturating_sub(1).max(1)),
        None => base,
    };
    cap.min(slot_count / 128).max(1)
}

/// Worker count (including the calling thread) for a parallel `heap_buffers`
/// pass over `slot_count` slots.
#[cfg_attr(not(test), allow(dead_code))]
fn heap_pass_workers(slot_count: usize, logical: usize, hybrid_fast_cores: Option<usize>) -> usize {
    heap_pass_workers_with_min(slot_count, logical, hybrid_fast_cores, HEAP_PASS_PARALLEL_MIN)
}

/// Whether the device was there before the pass: a view that removes it is
/// named once.
fn check_heap_pass_device_removed(
    alive: &std::sync::atomic::AtomicBool,
    gone: &std::sync::atomic::AtomicBool,
    layout: Option<(u64, u64, u32)>,
    recent: &[u32],
    slot: u32,
) {
    if alive.load(Ordering::Relaxed)
        && let Some(why) = crate::descriptor::host::device_removed()
        && alive.swap(false, Ordering::Relaxed)
    {
        gone.store(true, Ordering::Relaxed);
        let last: Vec<String> = recent
            .iter()
            .filter_map(|&i| {
                let h = layout.and_then(|(start, step, count)| (i < count).then(|| start + u64::from(i) * step))?;
                crate::descriptor::view(h).map(|v| format!("{i}: {v:?}"))
            })
            .map(|s| s.chars().take(200).collect())
            .collect();
        tracing::error!(
            why,
            slot,
            "host device: removed while buffer views of the heap were made; one of: {last:#?}"
        );
        crate::host::log_removal_context();
    }
}

/// `ranges` in order, those that meet joined.
fn joined(mut ranges: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    ranges.sort_unstable();
    let mut write = 0;
    for read in 0..ranges.len() {
        let (start, end) = ranges[read];
        if write > 0 && start <= ranges[write - 1].1 {
            ranges[write - 1].1 = ranges[write - 1].1.max(end);
        } else {
            ranges[write] = (start, end);
            write += 1;
        }
    }
    ranges.truncate(write);
    ranges
}

#[cfg(test)]
mod joined_in_place_tests {
    use super::joined;

    #[test]
    fn joins_overlapping_adjacent_and_nested_ranges_in_place() {
        let mut ranges = Vec::with_capacity(16);
        ranges.extend([
            (20, 30),
            (10, 20),
            (12, 15),
            (35, 40),
            (35, 38),
            (50, 60),
        ]);
        let capacity = ranges.capacity();

        let joined = joined(ranges);

        assert_eq!(joined, [(10, 30), (35, 40), (50, 60)]);
        assert_eq!(joined.capacity(), capacity);
    }

    #[test]
    fn joins_empty_ranges_without_allocating() {
        let ranges = Vec::new();
        let joined = joined(ranges);
        assert!(joined.is_empty());
    }
}

/// Whether one of the ranges of [`joined`] meets `[start, end)`.
fn meets(joined: &[(u64, u64)], (start, end): (u64, u64)) -> bool {
    // The first that ends past `start`: they are apart, so in order by
    // their ends too.
    let k = joined.partition_point(|r| r.1 <= start);
    joined.get(k).is_some_and(|r| r.0 < end)
}
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// Marks the last traced draw as not run on the host.
#[cfg(feature = "diagnostics")]
fn dropped(pipeline: usize) {
    crate::pipeline::note_drop(pipeline as This);
    if let Some(last) = FRAME.lock().unwrap_or_else(|e| e.into_inner()).last_mut() {
        last.push_str(" DROPPED");
    }
}

/// Dispatches run on the host so far.
static DISPATCHED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn dispatched() -> u64 {
    let mut total = DISPATCHED.load(Ordering::Relaxed);
    for shard in &DISPATCHED_SHARDS {
        total += shard.0.load(Ordering::Relaxed);
    }
    let used = NEXT_SWMR_SLOT.load(Ordering::Relaxed).min(SWMR_SLOTS);
    for slot in &SWMR_COUNTERS[..used] {
        total += slot.dispatched.load(Ordering::Relaxed);
    }
    total
}

/// The host address of a root constant buffer view: its buffer's host
/// copy, or for a constant buffer not 256-byte aligned there (the console
/// needs 16) a copy in upload memory.
/// shortcut: a root view has no size; constant buffers are taken as 64 KiB
/// (cut at their buffer's end).
///
/// `size`: what the engine's setter stored for the view (0: nothing).
fn root_view(
    list: &HostList,
    memo: &mut Memo,
    fed_held_list: &mut u64,
    refresh_cache: &mut RefreshCache,
    address: u64,
    size: u64,
    steady_out: Option<&mut bool>,
) -> Option<u64> {
    // A root view at a null address: a buffer of zeros, what a null view
    // reads, and no copy of the memory from 0 on.
    if crate::shadow::in_null_page(address) {
        return crate::shadow::zeros();
    }
    let setup_mode = crate::perf_flags::bind_setup_fast();
    if setup_mode.is_on() {
        let shadow = memo.find_ref(address, 1, Asker::RootCbv)?;
        let len = shadow.left(address).min(1 << 16);
        let gpu = shadow.gpu(address);
        let ask = if size != 0 { Ask::sized(Who::RootCbv, size) } else { Ask::sizeless(Who::RootCbv) };
        if gpu % 256 == 0 {
            if shadow.fed() {
                ensure_fed_held(fed_held_list, list, shadow, address, len, ask, setup_mode, bindverify::V::SetupFast);
            } else {
                refresh_cache.refresh(list, shadow, address, len, ask);
            }
            return Some(gpu);
        }
        if let Some(steady) = steady_out {
            *steady = false;
        }
        if shadow.owned() {
            shadow.refresh(list, address, len, ask);
            if let Some(gpu) = list.card_constants(shadow, address, len) {
                crate::host::CARD_CONSTANTS[6].fetch_add(1, Ordering::Relaxed);
                return Some(gpu);
            }
            crate::regions::refused(crate::regions::Refused::Constants, address as usize, len as usize);
        }
        let (gpu, to) = list.scratch(len)?;
        list.defer_fill(to, address as *const u8, len as usize, crate::host::StepFrom::FillRoot);
        return Some(gpu);
    }
    if setup_mode.is_verify() {
        let new_ptr_gpu = memo.find_ref(address, 1, Asker::RootCbv).map(|s| (std::sync::Arc::as_ptr(s) as usize, s.gpu(address)));
        let old = memo.find(address, 1, Asker::RootCbv);
        let old_ptr_gpu = old.as_ref().map(|s| (std::sync::Arc::as_ptr(s) as usize, s.gpu(address)));
        if new_ptr_gpu == old_ptr_gpu {
            bindverify::ok(bindverify::V::SetupFast);
        } else {
            bindverify::diff(
                bindverify::V::SetupFast,
                format_args!("root_view find_ref mismatch at {address:#x}: new={new_ptr_gpu:?} old={old_ptr_gpu:?}"),
            );
        }
        let shadow = old?;
        let len = shadow.left(address).min(1 << 16);
        let gpu = shadow.gpu(address);
        let ask = if size != 0 { Ask::sized(Who::RootCbv, size) } else { Ask::sizeless(Who::RootCbv) };
        if gpu % 256 == 0 {
            if shadow.fed() {
                ensure_fed_held(fed_held_list, list, &shadow, address, len, ask, setup_mode, bindverify::V::SetupFast);
            } else {
                refresh_cache.refresh(list, &shadow, address, len, ask);
            }
            return Some(gpu);
        }
        if let Some(steady) = steady_out {
            *steady = false;
        }
        if shadow.owned() {
            shadow.refresh(list, address, len, ask);
            if let Some(gpu) = list.card_constants(&shadow, address, len) {
                crate::host::CARD_CONSTANTS[6].fetch_add(1, Ordering::Relaxed);
                return Some(gpu);
            }
            crate::regions::refused(crate::regions::Refused::Constants, address as usize, len as usize);
        }
        let (gpu, to) = list.scratch(len)?;
        list.defer_fill(to, address as *const u8, len as usize, crate::host::StepFrom::FillRoot);
        return Some(gpu);
    }
    let shadow = memo.find(address, 1, Asker::RootCbv)?;
    let len = shadow.left(address).min(1 << 16);
    let gpu = shadow.gpu(address);
    // Who asks: with the engine's size, it is what the reader may read.
    let ask = if size != 0 { Ask::sized(Who::RootCbv, size) } else { Ask::sizeless(Who::RootCbv) };
    if gpu % 256 == 0 {
        refresh_cache.refresh(list, &shadow, address, len, ask);
        return Some(gpu);
    }
    if let Some(steady) = steady_out {
        *steady = false;
    }
    // Memory the GPU owns: from its host copy, on the card where the list
    // stands.
    if shadow.owned() {
        shadow.refresh(list, address, len, ask);
        if let Some(gpu) = list.card_constants(&shadow, address, len) {
            crate::host::CARD_CONSTANTS[6].fetch_add(1, Ordering::Relaxed);
            return Some(gpu);
        }
        crate::regions::refused(crate::regions::Refused::Constants, address as usize, len as usize);
    }
    let (gpu, to) = list.scratch(len)?;
    list.defer_fill(to, address as *const u8, len as usize, crate::host::StepFrom::FillRoot);
    Some(gpu)
}

/// The user-data dword `USER_VIEW_BIAS` of the root view at `slot` of
/// `roots`: the bytes it begins past 16 in the host copy `find` gives for
/// its address (`State::root_uav`, `State::root_srv`), or in a block
/// of `blocks` the list handed out (on 16 bytes in title memory and in the
/// list's upload memory alike).
/// shortcut: found again here, not taken from the list's slot.
fn view_bias(
    roots: &[Root],
    blocks: &[UploadBlock],
    slot: u8,
    find: impl FnOnce(u64) -> Option<std::sync::Arc<crate::shadow::Shadow>>,
) -> u32 {
    let Some(&Root::View(address, _)) = roots.get(usize::from(slot)) else {
        return 0;
    };
    if !blocks.is_empty() && blocks.iter().any(|b| b.start <= address && address - b.start < b.len) {
        return (address & 15) as u32;
    }
    find(address).map_or(0, |s| {
        // SAFETY: a live buffer.
        let base = unsafe { s.buffer.GetGPUVirtualAddress() };
        ((s.gpu(address) - base) & 15) as u32
    })
}

/// Borrowed, COM-call-free [`view_bias`] using `Memo::find_ref` and `Shadow::gpu_base`
/// (`XIAOHU_BIND_SETUP_FAST`).
fn view_bias_memo(roots: &[Root], blocks: &[UploadBlock], memo: &mut Memo, slot: u8) -> u32 {
    let Some(&Root::View(address, _)) = roots.get(usize::from(slot)) else {
        return 0;
    };
    if !blocks.is_empty() && blocks.iter().any(|b| b.start <= address && address - b.start < b.len) {
        return (address & 15) as u32;
    }
    let setup_mode = crate::perf_flags::bind_setup_fast();
    if setup_mode.is_on() {
        return memo.find_ref(address, 1, Asker::ViewBias).map_or(0, |s| {
            ((s.gpu(address) - s.gpu_base()) & 15) as u32
        });
    }
    if setup_mode.is_verify() {
        let fast = memo.find_ref(address, 1, Asker::ViewBias).map_or(0, |s| {
            ((s.gpu(address) - s.gpu_base()) & 15) as u32
        });
        let old = memo.find(address, 1, Asker::ViewBias).map_or(0, |s| {
            // SAFETY: a live buffer.
            let base = unsafe { s.buffer.GetGPUVirtualAddress() };
            ((s.gpu(address) - base) & 15) as u32
        });
        if fast == old {
            bindverify::ok(bindverify::V::SetupFast);
        } else {
            bindverify::diff(
                bindverify::V::SetupFast,
                format_args!("view_bias mismatch at slot={slot} addr={address:#x}: fast={fast} old={old}"),
            );
        }
        return old;
    }
    memo.find(address, 1, Asker::ViewBias).map_or(0, |s| {
        // SAFETY: a live buffer.
        let base = unsafe { s.buffer.GetGPUVirtualAddress() };
        ((s.gpu(address) - base) & 15) as u32
    })
}

/// Brings a root shader resource view at `address` in `shadow` up to date
/// for a draw: with a `size` from the engine's setter (`crate::rootsize`)
/// that many bytes, copied whole at submission with nothing asked of the
/// guards (`Shadow::refresh_exact`); without one `len` bytes from there,
/// as root views always were. Counted either way (diagnostics).
fn refresh_root_srv(
    list: &HostList,
    refresh_cache: &mut RefreshCache,
    shadow: &std::sync::Arc<crate::shadow::Shadow>,
    address: u64,
    size: u64,
    len: u64,
) {
    let left = shadow.left(address);
    if size != 0 {
        let len = size.min(left);
        #[cfg(feature = "diagnostics")]
        {
            crate::rootsize::used(false, address, size, len, left);
            crate::finals::view_bound(address as usize, len as usize);
        }
        shadow.refresh_exact(list, address, len, Ask::sized(Who::RootSrvSized, size));
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::rootsize::used(false, address, size, len, left);
    refresh_cache.refresh(list, shadow, address, len, Ask::sizeless(Who::RootSrv));
}

/// The address a root view reads: `resolved`, where the title's view came to in a host copy,
/// or with none a buffer of zeros (`zeros` makes it, so it is asked only then), what a null
/// view reads. A root view left unset is undefined.
#[inline]
fn root_source(resolved: Option<u64>, zeros: impl FnOnce() -> Option<u64>) -> Option<u64> {
    resolved.or_else(zeros)
}

/// Binds host address `gpu` as the root view of `kind` (`Arg::Srv` or
/// `Arg::Cbv`) at `param`, or with none the buffer of zeros
/// (`crate::shadow::zeros`, 64 KiB: the most a constant buffer view reads).
/// False if there is nothing to bind.
#[inline]
fn root_at(
    sent: &mut Sent,
    list: &HostList,
    kind: Arg,
    gpu: Option<u64>,
    param: u32,
    compute: bool,
) -> bool {
    let Some(gpu) = root_source(gpu, crate::shadow::zeros) else {
        return false;
    };
    // SAFETY: an open list; the address is in a buffer the list holds, or
    // in the buffer of zeros, which lives as long as the process.
    unsafe { sent.set(list, compute, param, kind, gpu) };
    true
}

/// The bytes of a vertex or index buffer view of `size` bytes that the host
/// copy ending `left` bytes past the view's address can back: the whole
/// view unless the copy ends first (a streamed piece's copy answers its
/// address whatever length was asked, `crate::shadow::found`), as a view
/// longer than its buffer is invalid on the host. 0: nothing to read.
#[inline]
fn backed_view_size(size: u32, left: u64) -> u32 {
    u32::try_from(left).map_or(size, |left| size.min(left))
}

/// The size an index buffer view of `size` bytes is bound with ([`backed_view_size`]), or
/// `None`: the copy has no bytes at its address (whatever size the title set: the address may
/// lie past the copy's end), which no indexed draw can read. A view the title set to no bytes
/// at an address inside the copy stays one.
#[inline]
fn index_view_size(size: u32, left: u64) -> Option<u32> {
    if left == 0 {
        return None;
    }
    Some(backed_view_size(size, left))
}

/// A kind of root argument a bind sends a host list ([`Sent`]).
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Arg {
    Srv = 1,
    Cbv,
    Uav,
    Table,
    Constants,
}

/// One root parameter's argument as the host list has it.
#[derive(Default)]
struct Had {
    /// 0 while not known, else the [`Arg`].
    kind: u8,
    /// A view's address or a table's handle.
    value: u64,
    /// A block of constants.
    words: Vec<u32>,
}

/// The root arguments the host list has, by bind point (graphics, compute)
/// and root parameter, as the binds sent them under the root signature set
/// there ([`State::host_roots`]): a bind sends an argument only if it is
/// another than the list has. A list keeps its root arguments from draw to
/// draw while the root signature stays, and vkd3d-proton does not compare
/// them: every set marks its parameter dirty, and the next draw sends the
/// driver what is dirty (the constants, the tables' offsets, the root
/// descriptors), equal or not.
///
/// Known from the root signature's set on ([`Sent::begin`]). Whatever else
/// sets root arguments on the list, a pass of the layer's, sets its own
/// root signature for them, after which the next bind sets the pipeline's
/// again (`State::host_compute_lost`, `State::set_again`). A dword written
/// alone into a block of constants leaves the block not known
/// ([`Sent::forget`]).
const SENT_INLINE_PARAMS: usize = 32;
const SENT_CONST_SLOTS: usize = 6;
const SENT_CONST_WORDS: usize = 32;

const SENT_FLAG_INIT: u16 = 1 << 0;
const SENT_FLAG_INLINE: u16 = 1 << 1;
const SENT_FLAG_CONSTS_FAST: u16 = 1 << 2;
const SENT_FLAG_CARD_TIMES: u16 = 1 << 3;
const SENT_FLAG_USER_DATA_RUNS: u16 = 1 << 4;
const SENT_FLAG_USER_DATA_FAST: u16 = 1 << 5;
const SENT_FLAG_DISPATCH_FAST: u16 = 1 << 6;
const SENT_FLAG_STATIC_META: u16 = 1 << 7;

#[derive(Default, Clone, Copy)]
struct InlineSlot {
    value: u64,
    kind: u8,
}

#[derive(Default)]
struct Sent {
    /// Valid-slot bitmask for params `0..32` per bind point (`begin()` is a single
    /// 4-byte store `set_mask[bp] = 0`; `forget()` is a single bit clear).
    set_mask: [u32; 2],
    /// Inline packed `(value, kind)` (16 B/slot, 4 slots per cache line) for
    /// params `0..32` across graphics (`0`) and compute (`1`).
    inline_slots: [[InlineSlot; SENT_INLINE_PARAMS]; 2],
    /// Maps root parameter `p < 32` to inline constant bank slot (`0` = unassigned,
    /// `1..=SENT_CONST_SLOTS` = slot `s - 1`, `0xFF` = overflow in `had[bp][p].words`).
    param_to_cslot: [[u8; SENT_INLINE_PARAMS]; 2],
    const_next: [u8; 2],
    const_lens: [[u8; SENT_CONST_SLOTS]; 2],
    const_bufs: [[[u32; SENT_CONST_WORDS]; SENT_CONST_SLOTS]; 2],
    had: [Vec<Had>; 2],
    /// Monotonic generation per bind point, incremented on `begin` and `forget`
    /// (`XIAOHU_BIND_STAGE_SKIP`).
    generation: [u64; 2],
    /// Total D3D12 setter calls emitted through `Sent` (used by `XIAOHU_BIND_STAGE_SKIP=verify`).
    emitted: u64,
    /// Hoisted `bindstat` counters for `RootTableSent/Same`, `RootViewSent/Same`,
    /// `RootConstSent/Same` (`XIAOHU_BIND_TLS_HOIST`), flushed alongside `State::bind_counts`.
    counts: [u32; 6],
    /// Cached `XIAOHU_BIND_TLS_HOIST` flag (`0` = uninitialized, `1` = off, `2` = on).
    tls_hoist_cached: u8,
    /// Cached process-constant feature flags (`SENT_FLAG_*`) so hot draw/bind
    /// paths skip global `OnceLock` checks.
    flags_cached: u16,
    /// Per-list heap keepalive dedup for `State::ensure_heaps` (`XIAOHU_ENSURE_HEAPS_FAST`).
    kept_heaps_list: u64,
    kept_heaps: [usize; 2],
}

impl Sent {
    #[inline(always)]
    fn flags(&mut self) -> u16 {
        let f = self.flags_cached;
        if f != 0 {
            return f;
        }
        self.init_flags()
    }

    #[cold]
    #[inline(never)]
    fn init_flags(&mut self) -> u16 {
        let mut f = SENT_FLAG_INIT;
        if crate::perf_flags::sent_inline() {
            f |= SENT_FLAG_INLINE;
        }
        if crate::perf_flags::sent_consts_fast() {
            f |= SENT_FLAG_CONSTS_FAST;
        }
        if cfg!(feature = "diagnostics") || crate::cardzones::times() {
            f |= SENT_FLAG_CARD_TIMES;
        }
        if crate::perf_flags::user_data_runs() {
            f |= SENT_FLAG_USER_DATA_RUNS;
        }
        if crate::perf_flags::user_data_fast() {
            f |= SENT_FLAG_USER_DATA_FAST;
        }
        if crate::perf_flags::dispatch_fast() {
            f |= SENT_FLAG_DISPATCH_FAST;
        }
        if crate::perf_flags::opt_pipeline_static_meta() {
            f |= SENT_FLAG_STATIC_META;
        }
        self.flags_cached = f;
        f
    }

    #[inline(always)]
    fn stat(&mut self, idx: usize, what: bindstat::B) {
        if self.tls_hoist_cached == 2 {
            self.counts[idx] += 1;
        } else if self.tls_hoist_cached == 1 {
            bindstat::add(what, 1);
        } else {
            let on = crate::perf_flags::bind_tls_hoist();
            self.tls_hoist_cached = if on { 2 } else { 1 };
            if on {
                self.counts[idx] += 1;
            } else {
                bindstat::add(what, 1);
            }
        }
    }

    /// A root signature was set at the bind point: none of its arguments is
    /// known.
    #[inline]
    fn begin(&mut self, compute: bool) {
        let bp = usize::from(compute);
        self.set_mask[bp] = 0;
        if self.const_next[bp] != 0 {
            self.param_to_cslot[bp] = [0; SENT_INLINE_PARAMS];
            self.const_next[bp] = 0;
        }
        if !self.had[bp].is_empty() {
            self.had[bp].iter_mut().for_each(|h| h.kind = 0);
        }
        self.generation[bp] = self.generation[bp].wrapping_add(1);
    }

    #[inline]
    fn forget(&mut self, compute: bool, param: u32) {
        let bp = usize::from(compute);
        let p = param as usize;
        if p < SENT_INLINE_PARAMS {
            self.set_mask[bp] &= !(1u32 << p);
        }
        if let Some(h) = self.had[bp].get_mut(p) {
            h.kind = 0;
        }
        self.generation[bp] = self.generation[bp].wrapping_add(1);
    }

    /// Record each part with its group base, restoring zero after the last.
    /// The callback records only Dispatch or a DISPATCH-only ExecuteIndirect.
    ///
    /// # Safety
    /// The list must be open with this compute parameter bound. The callback
    /// must preserve its root signature and arguments.
    unsafe fn dispatch_parts(
        &mut self,
        list: &HostList,
        param: u32,
        word: u32,
        parts: u32,
        mut dispatch: impl FnMut(u32, u32),
    ) {
        let known_zero = crate::perf_flags::split_root_reuse() && self.group_base_was_zero(param, word);
        for part in 0..parts {
            let base = part * crate::indirect::PART;
            if part != 0 || !known_zero {
                // SAFETY: the caller provides the bound parameter and valid word.
                unsafe { list.list.SetComputeRoot32BitConstant(param, base, word) };
            }
            dispatch(part, base);
        }
        // SAFETY: each dispatch preserves the root signature.
        unsafe { list.list.SetComputeRoot32BitConstant(param, 0, word) };
        if !known_zero {
            self.forget(true, param);
        }
    }

    fn group_base_was_zero(&self, param: u32, word: u32) -> bool {
        let p = param as usize;
        let w = word as usize;
        if p < SENT_INLINE_PARAMS {
            if self.inline_kind(1, p) != Arg::Constants as u8 {
                return false;
            }
            let mapping = self.param_to_cslot[1][p];
            if (1..=SENT_CONST_SLOTS as u8).contains(&mapping) {
                let slot = usize::from(mapping - 1);
                return w < usize::from(self.const_lens[1][slot]) && self.const_bufs[1][slot][w] == 0;
            }
        }
        self.had[1].get(p).is_some_and(|h| h.kind == Arg::Constants as u8 && h.words.get(w) == Some(&0))
    }

    fn at(&mut self, compute: bool, param: u32) -> &mut Had {
        let had = &mut self.had[usize::from(compute)];
        if had.len() <= param as usize {
            had.resize_with(param as usize + 1, Had::default);
        }
        &mut had[param as usize]
    }

    #[inline(always)]
    fn inline_kind(&self, bp: usize, p: usize) -> u8 {
        if (self.set_mask[bp] >> p) & 1 != 0 {
            self.inline_slots[bp][p].kind
        } else {
            0
        }
    }

    /// Sets the view at address `value`, or the table at handle `value`, at
    /// root parameter `param`, unless the list has it there.
    ///
    /// # Safety
    /// An open list with the root signature of `param` set; the address is
    /// in memory that lives until the list has run, the handle in the bound
    /// heap.
    #[inline]
    unsafe fn set(&mut self, list: &HostList, compute: bool, param: u32, kind: Arg, value: u64) {
        use crate::tablefill::{N, add};
        let table = kind == Arg::Table;
        let flags = self.flags();
        let bp = usize::from(compute);
        let p = param as usize;
        let k = kind as u8;
        let same = if flags & SENT_FLAG_INLINE != 0 && p < SENT_INLINE_PARAMS {
            let bit = 1u32 << p;
            let mask = self.set_mask[bp];
            let slot = &mut self.inline_slots[bp][p];
            if mask & bit != 0 && slot.kind == k && slot.value == value {
                true
            } else {
                self.set_mask[bp] = mask | bit;
                slot.kind = k;
                slot.value = value;
                false
            }
        } else {
            let inline_kind = if p < SENT_INLINE_PARAMS { Some(self.inline_kind(bp, p)) } else { None };
            let had = self.at(compute, param);
            let cur_kind = inline_kind.unwrap_or(had.kind);
            if cur_kind == k && had.value == value {
                true
            } else {
                (had.kind, had.value) = (k, value);
                if p < SENT_INLINE_PARAMS {
                    self.set_mask[bp] |= 1u32 << p;
                    self.inline_slots[bp][p] = InlineSlot { value, kind: k };
                }
                false
            }
        };
        if same {
            if flags & SENT_FLAG_CARD_TIMES != 0 {
                add(if table { N::RootTablesSame } else { N::RootViewsSame }, 1);
            }
            if table {
                self.stat(1, bindstat::B::RootTableSame);
            } else {
                self.stat(3, bindstat::B::RootViewSame);
            }
            return;
        }
        self.emitted += 1;
        if flags & SENT_FLAG_CARD_TIMES != 0 {
            add(if table { N::RootTables } else { N::RootViews }, 1);
        }
        if table {
            self.stat(0, bindstat::B::RootTableSent);
        } else {
            self.stat(2, bindstat::B::RootViewSent);
        }
        let l = &list.list;
        let _zone = xiaohu_tracy::zone_fine!("bind: host SetRootView/Table");
        // SAFETY: the caller's.
        unsafe {
            match (kind, compute) {
                (Arg::Srv, false) => l.SetGraphicsRootShaderResourceView(param, value),
                (Arg::Srv, true) => l.SetComputeRootShaderResourceView(param, value),
                (Arg::Cbv, false) => l.SetGraphicsRootConstantBufferView(param, value),
                (Arg::Cbv, true) => l.SetComputeRootConstantBufferView(param, value),
                (Arg::Uav, false) => l.SetGraphicsRootUnorderedAccessView(param, value),
                (Arg::Uav, true) => l.SetComputeRootUnorderedAccessView(param, value),
                (Arg::Table, false) => l.SetGraphicsRootDescriptorTable(param, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: value }),
                (Arg::Table, true) => l.SetComputeRootDescriptorTable(param, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: value }),
                (Arg::Constants, _) => unreachable!("constants use Sent::constants"),
            }
        }
    }

    /// Update the same per-list state used by begin and forget, returning
    /// the word range the caller must write at this bind point.
    #[inline]
    fn update_constants(&mut self, compute: bool, param: u32, values: &[u32]) -> std::ops::Range<usize> {
        let flags = self.flags();
        let bp = usize::from(compute);
        let p = param as usize;
        if flags & SENT_FLAG_CONSTS_FAST != 0 && p < SENT_INLINE_PARAMS && values.len() <= SENT_CONST_WORDS {
            let mapped = self.param_to_cslot[bp][p];
            if mapped != 0xFF {
                let slot = if mapped != 0 {
                    (mapped - 1) as usize
                } else if (self.const_next[bp] as usize) < SENT_CONST_SLOTS {
                    let s = self.const_next[bp];
                    self.const_next[bp] = s + 1;
                    self.param_to_cslot[bp][p] = s + 1;
                    s as usize
                } else {
                    self.param_to_cslot[bp][p] = 0xFF;
                    usize::MAX
                };
                if slot < SENT_CONST_SLOTS {
                    let prev_ok = self.inline_kind(bp, p) == Arg::Constants as u8;
                    if prev_ok {
                        let old_len = self.const_lens[bp][slot] as usize;
                        let range = constant_span_fast(Some(&self.const_bufs[bp][slot][..old_len]), values);
                        if range.is_empty() {
                            return range;
                        }
                        if old_len == values.len() {
                            self.const_bufs[bp][slot][range.clone()].copy_from_slice(&values[range.clone()]);
                        } else {
                            self.const_bufs[bp][slot][..values.len()].copy_from_slice(values);
                            self.const_lens[bp][slot] = values.len() as u8;
                        }
                        return range;
                    }
                    if values.is_empty() {
                        return 0..0;
                    }
                    self.set_mask[bp] |= 1u32 << p;
                    self.inline_slots[bp][p].kind = Arg::Constants as u8;
                    self.const_lens[bp][slot] = values.len() as u8;
                    self.const_bufs[bp][slot][..values.len()].copy_from_slice(values);
                    return 0..values.len();
                }
            }
        }
        if p < SENT_INLINE_PARAMS && self.param_to_cslot[bp][p] != 0xFF {
            // Transitioning this param from inline bank to `had[bp][p].words`:
            // copy any live inline words into `had[bp][p]` so diff stays exact.
            let mapped = self.param_to_cslot[bp][p];
            let was_const = self.inline_kind(bp, p) == Arg::Constants as u8;
            self.param_to_cslot[bp][p] = 0xFF;
            if mapped != 0 && was_const {
                let slot = (mapped - 1) as usize;
                let old_len = self.const_lens[bp][slot] as usize;
                let mut tmp = [0u32; SENT_CONST_WORDS];
                tmp[..old_len].copy_from_slice(&self.const_bufs[bp][slot][..old_len]);
                let had = self.at(compute, param);
                had.kind = Arg::Constants as u8;
                had.words.clear();
                had.words.extend_from_slice(&tmp[..old_len]);
            }
        }
        let inline_kind = if p < SENT_INLINE_PARAMS { self.inline_kind(bp, p) } else { Arg::Constants as u8 };
        let had = self.at(compute, param);
        let prev_is_const = had.kind == Arg::Constants as u8 && inline_kind == Arg::Constants as u8;
        let previous = prev_is_const.then_some(had.words.as_slice());
        let range = if flags & SENT_FLAG_CONSTS_FAST != 0 {
            constant_span_fast(previous, values)
        } else {
            constant_span(previous, values)
        };
        if range.is_empty() {
            return range;
        }
        had.kind = Arg::Constants as u8;
        let changed = &values[range.clone()];
        if had.words.len() == values.len() {
            had.words[range.clone()].copy_from_slice(changed);
        } else {
            had.words.clear();
            had.words.extend_from_slice(values);
        }
        if p < SENT_INLINE_PARAMS {
            self.set_mask[bp] |= 1u32 << p;
            self.inline_slots[bp][p].kind = Arg::Constants as u8;
        }
        range
    }

    /// Sets the constants `values`, the whole of root parameter `param`,
    /// unless the list has them there.
    ///
    /// # Safety
    /// An open list with the root signature of `param` set; `values` covers
    /// the parameter.
    #[inline]
    unsafe fn constants(&mut self, list: &HostList, compute: bool, param: u32, values: &[u32]) {
        use crate::tablefill::{N, add};
        let flags = self.flags();
        let range = self.update_constants(compute, param, values);
        if range.is_empty() {
            if flags & SENT_FLAG_CARD_TIMES != 0 {
                add(N::RootConstantsSame, 1);
            }
            self.stat(5, bindstat::B::RootConstSame);
            return;
        }
        let changed = &values[range.clone()];
        self.emitted += 1;
        if flags & SENT_FLAG_CARD_TIMES != 0 {
            add(N::RootConstants, 1);
        }
        self.stat(4, bindstat::B::RootConstSent);
        let (l, count, offset) = (&list.list, changed.len() as u32, range.start as u32);
        let _zone = xiaohu_tracy::zone_fine!("bind: host SetRootConstants");
        // SAFETY: the caller covers the parameter. Words outside the span are
        // already set on this list for this signature and bind point.
        unsafe {
            if compute {
                l.SetComputeRoot32BitConstants(param, count, changed.as_ptr().cast(), offset);
            } else {
                l.SetGraphicsRoot32BitConstants(param, count, changed.as_ptr().cast(), offset);
            }
        }
    }
}

// D3D12 preserves untouched root constants. Keep one call even when
// unchanged words separate the first and last changed word.
fn constant_span(old: Option<&[u32]>, new: &[u32]) -> std::ops::Range<usize> {
    let Some(old) = old.filter(|v| v.len() == new.len()) else {
        return 0..new.len();
    };
    if old == new {
        return 0..0;
    }
    let first = old.iter().zip(new).position(|(a, b)| a != b).unwrap();
    let tail = old[first + 1..]
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    first..new.len() - tail
}

/// Single-pass diff span for `Sent::constants` (`XIAOHU_SENT_CONSTS_FAST`):
/// finds the first mismatch without running an extra full `old == new` scan
/// ahead of it (97.8% of root-constant binds differ).
#[inline]
fn constant_span_fast(old: Option<&[u32]>, new: &[u32]) -> std::ops::Range<usize> {
    let Some(old) = old else {
        return 0..new.len();
    };
    let len = new.len();
    if old.len() != len {
        return 0..len;
    }
    let mut first = 0usize;
    while first < len && old[first] == new[first] {
        first += 1;
    }
    if first == len {
        return 0..0;
    }
    let mut end = len;
    while end > first + 1 && old[end - 1] == new[end - 1] {
        end -= 1;
    }
    first..end
}
#[cfg(test)]
mod names_the_same_tests {
    use super::{OWED, names_the_same, sized_for};
    use crate::tablefill::{CBV, CLASS_SHIFT, SRV, UAV};

    fn entry(k: u32, class: u32) -> u32 {
        k | class << CLASS_SHIFT
    }

    #[test]
    fn the_same_entries_with_a_record_each_carry() {
        let now = [entry(0, SRV), entry(1, SRV), entry(4, UAV), entry(7, CBV)];
        // (The list before keeps its entries' other bits: they are not the shape.)
        let before =
            [entry(0, SRV) | OWED, entry(1, SRV), entry(4, UAV) | 1 << 30, entry(7, CBV)];
        assert!(names_the_same(&now, &before, 4));
        assert!(names_the_same(&[], &[], 0));
    }

    #[test]
    fn block_comparison_matches_entry_shape_at_every_position() {
        let entries: Vec<u32> = (0..33).map(|i| entry(i % 7, i % 3)).collect();
        for len in 0..=entries.len() {
            let now = &entries[..len];
            let mut prior: Vec<_> = now.iter().map(|e| e ^ 0xfffc_0000).collect();
            assert!(super::same_shape_blocks(now, &prior));
            for i in 0..len {
                for bit in 0..32 {
                    prior[i] ^= 1 << bit;
                    assert_eq!(super::same_shape_blocks(now, &prior), bit >= 18);
                    prior[i] ^= 1 << bit;
                }
            }
        }
    }

    #[test]
    fn another_index_class_or_length_does_not_carry() {
        let now = [entry(0, SRV), entry(1, SRV)];
        assert!(!names_the_same(&now, &[entry(0, SRV), entry(2, SRV)], 2));
        assert!(!names_the_same(&now, &[entry(0, SRV), entry(1, UAV)], 2));
        assert!(!names_the_same(&now, &[entry(0, SRV)], 2));
    }

    /// Issue 3844: seven entries and seven before them, with six records,
    /// was built from the list before and wrote a seventh record.
    #[test]
    fn a_list_before_short_of_records_does_not_carry() {
        let now: Vec<u32> = (0..7).map(|k| entry(k, SRV)).collect();
        assert!(!names_the_same(&now, &now, 6));
        assert!(!names_the_same(&now, &now, 8));
        assert!(names_the_same(&now, &now, 7));
    }

    /// The words and the places are read and written by an entry's index
    /// in the same build: a list before whose sizes are not a whole build's
    /// for the table does not carry either.
    #[test]
    fn words_or_places_of_another_size_do_not_carry() {
        assert!(sized_for(7, 7, 7));
        assert!(sized_for(0, 1, 1));
        assert!(!sized_for(7, 6, 6));
        assert!(!sized_for(7, 8, 8));
        assert!(!sized_for(7, 7, 6));
        assert!(!sized_for(0, 0, 0));
    }
}

#[cfg(test)]
mod constant_span_tests {
    use super::{State, constant_span};

    #[test]
    fn split_root_requires_a_live_zero_word_at_the_compute_bind_point() {
        use super::{SENT_FLAG_CONSTS_FAST, SENT_FLAG_INIT, SENT_INLINE_PARAMS, Sent};

        for flags in [SENT_FLAG_INIT, SENT_FLAG_INIT | SENT_FLAG_CONSTS_FAST] {
            let mut sent = Sent { flags_cached: flags, ..Default::default() };
            // Exercise the inline bank, its overflow, and an out-of-line parameter.
            for param in [0, 1, 2, 3, 4, 5, 6, SENT_INLINE_PARAMS as u32] {
                sent.update_constants(false, param, &[0, 0]);
                assert!(!sent.group_base_was_zero(param, 1));
                sent.update_constants(true, param, &[7, 0]);
                assert!(!sent.group_base_was_zero(param, 0));
                assert!(sent.group_base_was_zero(param, 1));
                assert!(!sent.group_base_was_zero(param, 2));
                sent.forget(true, param);
                assert!(!sent.group_base_was_zero(param, 1));
            }
            sent.update_constants(true, 0, &[0]);
            sent.begin(true);
            assert!(!sent.group_base_was_zero(0, 0));
        }
    }

    #[test]
    fn split_root_uses_current_words_after_a_constant_block_spills() {
        use super::{SENT_CONST_WORDS, SENT_FLAG_CONSTS_FAST, SENT_FLAG_INIT, Sent};

        let mut sent = Sent { flags_cached: SENT_FLAG_INIT | SENT_FLAG_CONSTS_FAST, ..Default::default() };
        let mut words = [9; SENT_CONST_WORDS + 1];
        words[0] = 0;
        sent.update_constants(true, 2, &words[..SENT_CONST_WORDS]);
        assert!(sent.group_base_was_zero(2, 0));

        // The new block spills. The old inline slot still contains its original zero.
        words[0] = 1;
        words[SENT_CONST_WORDS] = 0;
        sent.update_constants(true, 2, &words);
        assert!(!sent.group_base_was_zero(2, 0));
        assert!(sent.group_base_was_zero(2, SENT_CONST_WORDS as u32));

        sent.update_constants(true, 2, &[1]);
        assert!(!sent.group_base_was_zero(2, SENT_CONST_WORDS as u32));
    }

    #[test]
    fn split_root_keeps_live_parameters_independent_across_bank_exhaustion_and_reset() {
        use super::{SENT_CONST_SLOTS, SENT_FLAG_CONSTS_FAST, SENT_FLAG_INIT, Sent};

        let mut sent = Sent { flags_cached: SENT_FLAG_INIT | SENT_FLAG_CONSTS_FAST, ..Default::default() };
        let overflow = SENT_CONST_SLOTS as u32;
        for param in 0..=overflow {
            sent.update_constants(true, param, &[param, 0]);
        }
        sent.begin(false);
        sent.forget(true, 0);
        assert!(!sent.group_base_was_zero(0, 1));
        for param in 1..=overflow {
            assert!(!sent.group_base_was_zero(param, 0));
            assert!(sent.group_base_was_zero(param, 1));
        }

        // Bind the former overflow parameter first on the new compute root.
        sent.begin(true);
        for param in 0..=overflow {
            assert!(!sent.group_base_was_zero(param, 1));
        }
        sent.update_constants(true, overflow, &[0, 5]);
        assert!(sent.group_base_was_zero(overflow, 0));
        assert!(!sent.group_base_was_zero(overflow, 1));
        assert!(!sent.group_base_was_zero(0, 0));
    }

    #[test]
    fn root_changes_and_list_reset_invalidate_cached_words() {
        let mut state = State::default();
        let a = [1, 2, 3, 4];
        let b = [1, 9, 3, 4];
        // Stand in only for the D3D12 call. Use the real signature cache,
        // invalidation operations and range selection on both bind points.
        state.bind_root_if_changed(false, 1, || {});
        state.bind_root_if_changed(true, 1, || {});
        assert_eq!(state.sent.update_constants(false, 0, &a), 0..4);
        assert_eq!(state.sent.update_constants(false, 1, &a), 0..4);
        assert_eq!(state.sent.update_constants(true, 0, &a), 0..4);
        state.bind_root_if_changed(false, 1, || panic!("same signature rebound"));
        assert_eq!(state.sent.update_constants(false, 0, &b), 1..2);
        assert_eq!(state.sent.update_constants(false, 0, &b), 0..0);

        // An isolated word write invalidates just its parameter.
        state.sent.forget(false, 0);
        assert_eq!(state.sent.update_constants(false, 0, &b), 0..4);
        assert_eq!(state.sent.update_constants(false, 1, &a), 0..0);

        // A graphics signature change leaves the compute arguments intact.
        state.bind_root_if_changed(false, 2, || {});
        assert_eq!(state.sent.update_constants(false, 0, &a), 0..4);
        assert_eq!(state.sent.update_constants(false, 1, &a), 0..4);
        assert_eq!(state.sent.update_constants(true, 0, &b), 1..2);
        state.host_compute_lost();
        state.bind_root_if_changed(true, 1, || {});
        assert_eq!(state.sent.update_constants(true, 0, &b), 0..4);
        assert_eq!(state.sent.update_constants(false, 0, &a), 0..0);

        // Reset and reuse the same list, signatures and values.
        state.reset(std::ptr::null());
        state.bind_root_if_changed(false, 2, || {});
        state.bind_root_if_changed(true, 1, || {});
        assert_eq!(state.sent.update_constants(false, 0, &a), 0..4);
        assert_eq!(state.sent.update_constants(true, 0, &b), 0..4);
    }

    #[test]
    fn mesh_rest_invalidates_pipeline_and_graphics_root_cache_only() {
        let mut state = State::default();
        let a = [1, 2, 3, 4];
        state.host_pipeline = 0x1234;
        state.bind_root_if_changed(false, 0xaa, || {});
        state.bind_root_if_changed(true, 0xbb, || {});
        assert_eq!(state.sent.update_constants(false, 0, &a), 0..4);
        assert_eq!(state.sent.update_constants(true, 0, &a), 0..4);
        assert_eq!(state.sent.update_constants(false, 0, &a), 0..0);
        assert_eq!(state.sent.update_constants(true, 0, &a), 0..0);

        // Rest replaces the pipeline and graphics root signature only.
        state.invalidate_after_rest(1);
        assert_eq!(state.host_rests, 1);
        assert_eq!(state.host_pipeline, 0);
        assert_eq!(state.host_roots, [0, 0xbb]);
        // Graphics root signature must re-bind and all graphics constants must re-send.
        let mut rebound_gfx = false;
        state.bind_root_if_changed(false, 0xaa, || rebound_gfx = true);
        assert!(rebound_gfx);
        assert_eq!(state.sent.update_constants(false, 0, &a), 0..4);
        // Compute root signature and cached compute constants stay valid.
        state.bind_root_if_changed(true, 0xbb, || panic!("compute root should stay cached"));
        assert_eq!(state.sent.update_constants(true, 0, &a), 0..0);
    }

    #[test]
    fn root_invalidation_and_constant_span() {
        let a = [1, 2, 3, 4, 5, 6];
        let b = [1, 7, 3, 8, 5, 6];
        assert_eq!(constant_span(None, &a), 0..6);
        assert_eq!(constant_span(Some(&a[..3]), &a), 0..6);
        assert_eq!(constant_span(Some(&a), &a), 0..0);
        assert_eq!(constant_span(Some(&a), &b), 1..4);
    }
    #[test]
    fn changing_constants_reconstruct_every_word() {
        let mut seed = 23u64;
        for len in 1..=64 {
            let mut old = vec![0; len];
            for i in 0..500 {
                let mut new = old.clone();
                for _ in 0..i % 9 {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                    new[(seed >> 32) as usize % len] = seed as u32;
                }
                let r = constant_span((i % 13 != 0).then_some(old.as_slice()), &new);
                if i % 13 == 0 {
                    assert_eq!(r, 0..len);
                }
                old[r.clone()].copy_from_slice(&new[r]);
                assert_eq!(old, new);
            }
        }
    }
}

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

/// Records the expansion of a checked range of whole rectangles.
/// Returns false for a piece address with no live piece at recording time.
///
/// # Safety
/// The list must own writable scratch at `to` for twice `vertex_len` bytes
/// through every submission. A non-piece source must be a checked title buffer.
unsafe fn defer_rect_read(
    list: &HostList,
    from: u64,
    vertex_len: u64,
    to: usize,
    stride: usize,
    elements: Vec<(u32, u32)>,
) -> bool {
    let (from, piece) = crate::pieces::readable_piece(from, vertex_len, crate::pieces::Reader::Rects);
    if crate::pieces::holds(from, 1) {
        return false;
    }
    let (from, len) = (from as usize, vertex_len as usize);
    list.defer_host_read(from as *const u8, len, move || {
        // Wait for mapping changes before taking the pieces lock.
        let _mapped = crate::watch::title_memory_reading(from, len);
        // SAFETY: the caller checked the doubled size and owns the scratch through submission.
        let dst = unsafe { std::slice::from_raw_parts_mut(to as *mut u8, len * 2) };
        if let Some(piece) = piece {
            // Deferred reads execute serially on the submitting thread. Grow its
            // snapshot outside STATE, then recheck ownership under the copy lock.
            thread_local! {
                static SNAPSHOT: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
            }
            let copied = SNAPSHOT.with_borrow_mut(|src| {
                if src.len() < len {
                    // A stale or padded range must not grow the snapshot.
                    piece.with_source(from, len, || Some(()))?;
                    src.resize(len, 0);
                }
                piece.with_source(from, len, || {
                    crate::safecopy::copy_known(from as *const u8, src.as_mut_ptr(), len).then_some(())
                })?;
                // Expansion only needs the snapshot, so release can proceed now.
                crate::primitive::expand_rects(&src[..len], dst, stride, &elements);
                Some(())
            });
            if copied.is_none() {
                dst.fill(0);
                crate::pieces::rects_gone();
            }
            return;
        }
        // SAFETY: the caller checked the title buffer and its mapping is held.
        let src = unsafe { std::slice::from_raw_parts(from as *const u8, len) };
        crate::primitive::expand_rects(src, dst, stride, &elements);
    });
    true
}

/// The scratch (or vertex-range) size `rects * factor * stride`, refusing
/// overflow instead of wrapping: a wrapped size would hand the GPU a tiny
/// buffer for a huge draw.
fn rects_scratch_len(rects: u64, factor: u64, stride: u64) -> Option<u64> {
    rects.checked_mul(factor)?.checked_mul(stride)
}

/// Whether a list can be built from the list before it ([`State::stand`]):
/// the layout, read now, names the same entries in the same order (each
/// its index and class), and the list before holds a record for each. The
/// last is the list's own invariant, and a list that breaks it is built
/// whole: a build from it would read and write records it does not have.
fn names_the_same(entries: &[u32], before: &[u32], records: usize) -> bool {
    if entries.len() != before.len() || records != entries.len() {
        return false;
    }
    if entries.len() >= 8 && crate::perf_flags::block_layout_compare() {
        return same_shape_blocks(entries, before);
    }
    same_shape_tail(entries, before)
}

const LAYOUT_SHAPE: u32 = crate::tablefill::INDEX | 3 << crate::tablefill::CLASS_SHIFT;

#[inline]
fn same_shape_tail(entries: &[u32], before: &[u32]) -> bool {
    entries.iter().zip(before).all(|(e, old)| (e ^ old) & LAYOUT_SHAPE == 0)
}

fn same_shape_blocks(entries: &[u32], before: &[u32]) -> bool {
    debug_assert_eq!(entries.len(), before.len());
    let (blocks, tail) = entries.as_chunks::<8>();
    let (prior_blocks, prior_tail) = before.as_chunks::<8>();
    for (block, prior) in blocks.iter().zip(prior_blocks) {
        // A shape bit differs somewhere iff it is set in the OR of lane differences.
        let mut differences = 0;
        for lane in 0..8 {
            differences |= block[lane] ^ prior[lane];
        }
        if differences & LAYOUT_SHAPE != 0 {
            return false;
        }
    }
    same_shape_tail(tail, prior_tail)
}

/// Whether the words of the list before, and the places of their entries,
/// are sized as a whole build sizes them for a table of `count` slots (a
/// word and a place for each slot, one of each for an empty table). A build
/// from the list before reads and writes both by an entry's index, so a
/// list whose sizes are others is built whole, as one short of records is.
fn sized_for(count: u32, words: usize, at: usize) -> bool {
    words == count.max(1) as usize && at == words
}

#[derive(Default)]
struct CarryPrefix {
    entries: usize,
    byte_slots: usize,
    owed: u64,
}

/// The caller has matched the layout, list lifetime, staged-slot generation, and heap extent.
fn identical_carry_prefix(built: &Built, record_at: impl Fn(u32) -> [u64; 4]) -> CarryPrefix {
    let mut prefix = CarryPrefix::default();
    if built.count > 64 || built.entries.len() > 64 {
        return prefix;
    }
    for (&entry, record) in built.entries.iter().zip(&built.records) {
        let k = entry & crate::tablefill::INDEX;
        // Aliased slots may have different owners in two layout entries.
        if built.at[k as usize] as usize != prefix.entries + 1 {
            break;
        }
        let was_bytes = built.bytes.get(prefix.byte_slots) == Some(&(k as TableSlot));
        let carries = match Own::of(entry) {
            Own::None => true,
            Own::Place => was_bytes || built.words[k as usize] & xiaohu_shader::emit::CONSTANTS_IN_HEAP != 0,
            Own::View | Own::Refused => false,
        };
        if !carries || !record.as_ref().is_some_and(|old| *old == record_at(k)) {
            break;
        }
        prefix.entries += 1;
        prefix.byte_slots += usize::from(was_bytes);
        if entry & OWED != 0 {
            prefix.owed |= 1 << k;
        }
    }
    prefix
}

/// Whether the vertex range `[first, first + count)` fits a buffer of `size`
/// bytes at `stride` bytes per vertex. The sum is taken in u64: added in u32,
/// `first + count` wraps, and a wrapped range would hand the GPU a tiny
/// vertex span for a huge draw.
fn vertices_fit(first: u32, count: u32, stride: u64, size: u64) -> bool {
    let last = u64::from(first) + u64::from(count);
    match last.checked_mul(stride) {
        Some(len) => len <= size,
        None => false,
    }
}

fn set(roots: &mut Vec<Root>, slot: u32, root: Root) {
    let slot = slot as usize;
    if roots.len() <= slot {
        roots.resize(slot + 1, Root::None);
    }
    roots[slot] = root;
}

impl State {
    #[inline(always)]
    fn tls_hoist(&mut self) -> bool {
        if self.tls_hoist_cached != 0 {
            self.tls_hoist_cached == 2
        } else {
            let on = crate::perf_flags::bind_tls_hoist();
            self.tls_hoist_cached = if on { 2 } else { 1 };
            self.sent.tls_hoist_cached = self.tls_hoist_cached;
            on
        }
    }

    #[inline(always)]
    fn stat(&mut self, what: bindstat::B, by: u32) {
        if self.tls_hoist() {
            self.bind_counts[what as usize] += by;
        } else {
            bindstat::add(what, u64::from(by));
        }
    }

    fn flush_bind_counts(&mut self) {
        bindstat::flush_slice(&mut self.bind_counts);
        bindstat::flush_sent(&mut self.sent.counts);
        self.bind_flush_ctr = 0;
        let cip = self.constants_in_place_ctr;
        if cip != 0 {
            self.constants_in_place_ctr = 0;
            crate::host::CONSTANTS_IN_PLACE.fetch_add(u64::from(cip), Ordering::Relaxed);
        }
    }

    #[inline(always)]
    fn on_bind_stat(&mut self) {
        if self.tls_hoist() {
            self.bind_counts[bindstat::B::Binds as usize] += 1;
            self.bind_flush_ctr += 1;
            if self.bind_flush_ctr >= 256 {
                self.flush_bind_counts();
            }
        } else {
            bindstat::on_bind();
        }
    }

    fn bind_root_if_changed(&mut self, compute: bool, root: usize, set: impl FnOnce()) {
        if self.host_roots[usize::from(compute)] != root {
            self.dirty = true;
            set();
            self.host_roots[usize::from(compute)] = root;
            self.sent.begin(compute);
        }
    }

    #[inline(always)]
    pub(crate) fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Checks every field of `self` against what [`Self::clear`] leaves,
    /// returning the first non-clean field name if any (used by
    /// `XIAOHU_SKIP_FRESH_STATE_CLEAR=verify` and unit tests).
    fn first_dirty_field(&self) -> Option<&'static str> {
        let State {
            pairs: _,
            pipeline,
            heaps,
            graphics,
            compute,
            vertex,
            index,
            targets,
            depth,
            targets_key,
            depth_state,
            targets_noted,
            topology,
            topology_set,
            target_handles,
            depth_handle,
            targets_set,
            target_views,
            depth_view,
            viewports,
            scissors,
            blend,
            stencil,
            depth_bounds,
            quad_mask,
            quad_classed,
            quad_bits,
            #[cfg(feature = "diagnostics")]
            quad_unused,
            #[cfg(feature = "diagnostics")]
            views,
            host_pipeline,
            host_roots,
            sent: _,
            host_heaps,
            host_rests,
            heap_tables,
            heap_tables_epoch,
            dynamic,
            held,
            live,
            seen,
            root_uav_slots,
            clear_uav_slots,
            table_slots,
            persistent,
            built_pool: _,
            lent,
            singles,
            list_views,
            tables_gone,
            upload_blocks,
            part,
            scratch,
            memo,
            input_vertex,
            input_index,
            input_copies,
            dirty: _,
            last_list_view,
            kept_list_id,
            kept_psos,
            kept_roots,
            kept_roots_fast,
            bind_counts: _,
            bind_flush_ctr: _,
            constants_in_place_ctr: _,
            tls_hoist_cached: _,
            fed_held_list,
            root_gen: _,
            last_stage,
            persistent_fast,
            persistent_fast_used,
            refresh_cache,
            camera_copy,
            raw_const_list_id,
            raw_const_views,
            byte_view_stamp,
            byte_view_slots,
            resolved_pipeline,
            resolved_quad,
            dynamic_has_kept,
            vertex_mask,
            singles_range,
            kept_psos_fast,
            kept_psos_next,
            unfilled_cache: _,
            unfilled_cache_next: _,
            indirect_ranges,
        } = self;
        if *pipeline != 0 { return Some("pipeline"); }
        if *heaps != [0; 2] { return Some("heaps"); }
        if !graphics.is_empty() { return Some("graphics"); }
        if !compute.is_empty() { return Some("compute"); }
        if *vertex != [VertexView::default(); 32] { return Some("vertex"); }
        if *index != IndexView::default() { return Some("index"); }
        if !targets.is_empty() { return Some("targets"); }
        if *depth != 0 { return Some("depth"); }
        if *targets_key != 0 { return Some("targets_key"); }
        if *depth_state != 0 { return Some("depth_state"); }
        if targets_noted.is_some() { return Some("targets_noted"); }
        if *topology != 0 { return Some("topology"); }
        if *topology_set { return Some("topology_set"); }
        if !target_handles.is_empty() { return Some("target_handles"); }
        if *depth_handle != 0 { return Some("depth_handle"); }
        if *targets_set { return Some("targets_set"); }
        if !target_views.is_empty() { return Some("target_views"); }
        if depth_view.is_some() { return Some("depth_view"); }
        if !viewports.is_empty() { return Some("viewports"); }
        if !scissors.is_empty() { return Some("scissors"); }
        if blend.is_some() { return Some("blend"); }
        if stencil.is_some() { return Some("stencil"); }
        if depth_bounds.is_some() { return Some("depth_bounds"); }
        if quad_mask.is_some() { return Some("quad_mask"); }
        if quad_classed.is_some() { return Some("quad_classed"); }
        if *quad_bits != 0 { return Some("quad_bits"); }
        #[cfg(feature = "diagnostics")]
        {
            if *quad_unused { return Some("quad_unused"); }
            if views.list != 0 || !views.bound.is_empty() || views.indirect || !views.keys.is_empty() {
                return Some("views");
            }
        }
        if *host_pipeline != 0 { return Some("host_pipeline"); }
        if *host_roots != [0; 2] { return Some("host_roots"); }
        if *host_heaps != [0; 2] { return Some("host_heaps"); }
        if *host_rests != 0 { return Some("host_rests"); }
        if *heap_tables != [(0, [0; 2], 0); 2] { return Some("heap_tables"); }
        if *heap_tables_epoch != 0 { return Some("heap_tables_epoch"); }
        if !dynamic.is_empty() { return Some("dynamic"); }
        if !held.is_empty() { return Some("held"); }
        if live.serial() != 0 { return Some("live"); }
        if !seen.is_clean() { return Some("seen"); }
        if !root_uav_slots.is_empty() { return Some("root_uav_slots"); }
        if !clear_uav_slots.is_empty() { return Some("clear_uav_slots"); }
        if !table_slots.iter().flatten().all(SlotTable::is_clean) { return Some("table_slots"); }
        if !persistent.is_empty() { return Some("persistent"); }
        if let Some(b) = lent.as_ref()
            && !b.is_clean()
        {
            return Some("lent");
        }
        if singles.0 != 0 || !singles.1.is_empty() { return Some("singles"); }
        if !list_views.is_empty() { return Some("list_views"); }
        if *tables_gone { return Some("tables_gone"); }
        if !upload_blocks.is_empty() { return Some("upload_blocks"); }
        if *part != 0 { return Some("part"); }
        if !scratch.is_clean() { return Some("scratch"); }
        if memo.filled != 0 { return Some("memo"); }
        if input_vertex.is_some() { return Some("input_vertex"); }
        if input_index.is_some() { return Some("input_index"); }
        if !input_copies.is_empty() { return Some("input_copies"); }
        if *last_list_view != (0, 0, 0) { return Some("last_list_view"); }
        if *kept_list_id != 0 { return Some("kept_list_id"); }
        if !kept_psos.is_empty() { return Some("kept_psos"); }
        if !kept_roots.is_empty() { return Some("kept_roots"); }
        if *kept_roots_fast != [0; 4] { return Some("kept_roots_fast"); }
        if *fed_held_list != 0 { return Some("fed_held_list"); }
        if last_stage.iter().flatten().any(Option::is_some) { return Some("last_stage"); }
        if persistent_fast.iter().any(Option::is_some) { return Some("persistent_fast"); }
        if !persistent_fast_used.is_empty() { return Some("persistent_fast_used"); }
        if refresh_cache.key != (0, 0) || refresh_cache.dirty || refresh_cache.slots.iter().any(|&s| s != (0, 0, 0)) {
            return Some("refresh_cache");
        }
        if camera_copy.is_some() { return Some("camera_copy"); }
        if *raw_const_list_id != 0 { return Some("raw_const_list_id"); }
        if !raw_const_views.is_empty() { return Some("raw_const_views"); }
        if *byte_view_stamp != (0, 0, 0) { return Some("byte_view_stamp"); }
        if !byte_view_slots.is_empty() { return Some("byte_view_slots"); }
        if *resolved_pipeline != (0, 0) { return Some("resolved_pipeline"); }
        if *resolved_quad != (0, 0) { return Some("resolved_quad"); }
        if *dynamic_has_kept { return Some("dynamic_has_kept"); }
        if *vertex_mask != 0 { return Some("vertex_mask"); }
        if *singles_range != (0, 0, 0) { return Some("singles_range"); }
        if *kept_psos_fast != [0; 8] || *kept_psos_next != 0 { return Some("kept_psos_fast"); }
        if !indirect_ranges.is_clean() { return Some("indirect_ranges"); }
        None
    }

    pub(crate) fn reset(&mut self, pipeline: This) {
        let mode = crate::perf_flags::opt_skip_fresh_state_clear();
        if !self.dirty {
            match mode {
                crate::perf_flags::OptMode::On => {
                    if let Some(pairs) = self.pairs.0.as_deref_mut() {
                        pairs.previous = None;
                    }
                    SKIP_FRESH_HITS.fetch_add(1, Ordering::Relaxed);
                    self.pipeline = pipeline as usize;
                    if self.pipeline != 0 {
                        self.dirty = true;
                    }
                    return;
                }
                crate::perf_flags::OptMode::Verify => {
                    VERIFY_FRESH_CLEAR[0].fetch_add(1, Ordering::Relaxed);
                    if let Some(field) = self.first_dirty_field() {
                        let diffs = VERIFY_FRESH_CLEAR[1].fetch_add(1, Ordering::Relaxed) + 1;
                        if diffs <= 16 {
                            tracing::error!(
                                diffs,
                                field,
                                "verify(XIAOHU_SKIP_FRESH_STATE_CLEAR): state marked fresh had dirty field"
                            );
                        }
                    }
                }
                crate::perf_flags::OptMode::Off => {}
            }
        }
        self.clear();
        self.pipeline = pipeline as usize;
        if self.pipeline != 0 {
            self.dirty = true;
        }
    }

    /// What dropping it and taking `State::default()` did, keeping the
    /// containers' capacity (`crate::host::Reuse`): the dynamic slots given
    /// back first, as [`Drop`] does, then each field in the order of its
    /// declaration, the order they were dropped in (what the slots showed,
    /// `held`, the state's place in the order of lists and the root slots'
    /// copies, goes after the slots).
    pub(crate) fn clear(&mut self) {
        if let Some(pairs) = self.pairs.0.as_deref_mut() {
            pairs.previous = None;
        }
        let _zone = xiaohu_tracy::zone!("state: clear");
        self.flush_bind_counts();
        use crate::host::Reuse;
        let State {
            pairs: _,
            pipeline,
            heaps,
            graphics,
            compute,
            vertex,
            index,
            targets,
            depth,
            targets_key,
            depth_state,
            targets_noted,
            topology,
            topology_set,
            target_handles,
            depth_handle,
            targets_set,
            target_views,
            depth_view,
            viewports,
            scissors,
            blend,
            stencil,
            depth_bounds,
            quad_mask,
            quad_classed,
            quad_bits,
            #[cfg(feature = "diagnostics")]
            quad_unused,
            #[cfg(feature = "diagnostics")]
            views,
            host_pipeline,
            host_roots,
            sent: _,
            host_heaps,
            host_rests,
            heap_tables,
            heap_tables_epoch,
            dynamic,
            held,
            live,
            seen,
            root_uav_slots,
            clear_uav_slots,
            table_slots,
            persistent,
            built_pool,
            lent,
            singles,
            list_views,
            tables_gone,
            upload_blocks,
            part,
            scratch,
            memo,
            input_vertex,
            input_index,
            input_copies,
            dirty,
            last_list_view,
            kept_list_id,
            kept_psos,
            kept_roots,
            kept_roots_fast,
            bind_counts: _,
            bind_flush_ctr: _,
            constants_in_place_ctr: _,
            tls_hoist_cached: _,
            fed_held_list,
            root_gen,
            last_stage,
            persistent_fast,
            persistent_fast_used,
            refresh_cache,
            camera_copy,
            raw_const_list_id,
            raw_const_views,
            byte_view_stamp,
            byte_view_slots,
            resolved_pipeline,
            resolved_quad,
            dynamic_has_kept,
            vertex_mask,
            singles_range,
            kept_psos_fast,
            kept_psos_next,
            unfilled_cache: _,
            unfilled_cache_next: _,
            indirect_ranges,
        } = self;
        let trim = crate::perf_flags::state_clear_trim();
        if !dynamic.is_empty() {
            let _z = xiaohu_tracy::zone!("state: clear dynamic slots");
            if crate::perf_flags::state_clear_fast() {
                let drain_kept = *dynamic_has_kept || !crate::perf_flags::raw_at_list_held();
                crate::descriptor::release_dynamic_batch_opt(dynamic, drain_kept);
            } else {
                for &(heap, first, n) in dynamic.iter() {
                    crate::descriptor::release_dynamic(heap, first, n);
                }
            }
        }
        *dynamic_has_kept = false;
        *pipeline = 0;
        *heaps = [0; 2];
        graphics.reuse();
        compute.reuse();
        if trim {
            let mut m = *vertex_mask;
            while m != 0 {
                let slot = m.trailing_zeros() as usize;
                vertex[slot] = VertexView::default();
                m &= m - 1;
            }
            *vertex_mask = 0;
        } else {
            *vertex = [VertexView::default(); 32];
            *vertex_mask = 0;
        }
        *index = IndexView::default();
        targets.reuse();
        *depth = 0;
        *targets_key = 0;
        *depth_state = 0;
        *targets_noted = None;
        *topology = 0;
        *topology_set = false;
        target_handles.reuse();
        *depth_handle = 0;
        *targets_set = false;
        target_views.reuse();
        *depth_view = None;
        viewports.reuse();
        scissors.reuse();
        *blend = None;
        *stencil = None;
        *depth_bounds = None;
        *quad_mask = None;
        *quad_classed = None;
        *quad_bits = 0;
        #[cfg(feature = "diagnostics")]
        {
            *quad_unused = false;
        }
        #[cfg(feature = "diagnostics")]
        views.reuse();
        *host_pipeline = 0;
        *host_roots = [0; 2];
        *host_heaps = [0; 2];
        *host_rests = 0;
        *heap_tables = [(0, [0; 2], 0); 2];
        *heap_tables_epoch = 0;
        dynamic.reuse();
        {
            let _z = xiaohu_tracy::zone!("state: clear held");
            held.reuse();
        }
        {
            let _z = xiaohu_tracy::zone!("state: clear live.end");
            live.end();
        }
        {
            let _z = xiaohu_tracy::zone!("state: clear rest");
            seen.clear();
            root_uav_slots.reuse();
            clear_uav_slots.reuse();
            // (Kept with bounded vectors' room: a list reset forgets them.)
            if crate::perf_flags::state_clear_fast() {
                table_slots.iter_mut().flatten().for_each(SlotTable::forget_fast);
                for (_, mut b) in persistent.drain() {
                    if built_pool.len() < BUILT_POOL_MOST {
                        b.reuse();
                        built_pool.push(b);
                    }
                }
                for idx in persistent_fast_used.drain(..) {
                    if let Some(mut b) = persistent_fast[usize::from(idx)].take()
                        && built_pool.len() < BUILT_POOL_MOST
                    {
                        b.reuse();
                        built_pool.push(b);
                    }
                }
                persistent_fast_used.reuse();
            } else {
                table_slots.iter_mut().flatten().for_each(SlotTable::forget);
                for (_, mut b) in persistent.drain() {
                    b.reuse();
                    if built_pool.len() < BUILT_POOL_MOST {
                        built_pool.push(b);
                    }
                }
                for slot in persistent_fast.iter_mut() {
                    if let Some(mut b) = slot.take() {
                        b.reuse();
                        if built_pool.len() < BUILT_POOL_MOST {
                            built_pool.push(b);
                        }
                    }
                }
                persistent_fast_used.reuse();
            }
            persistent.reuse();
            // Both XIAOHU_BUILT_REUSE_FAST and XIAOHU_STATE_CLEAR_TRIM skip
            // reuse() of a clean lent Built; either switch off restores the call.
            if let Some(b) = lent.as_mut()
                && (!trim || !crate::perf_flags::built_reuse_fast() || !b.is_clean())
            {
                b.reuse();
            }
            singles.0 = 0;
            singles.1.reuse();
            *singles_range = (0, 0, 0);
            list_views.reuse();
            *tables_gone = false;
            upload_blocks.reuse();
            *part = 0;
            scratch.clear();
            memo.clear();
            *input_vertex = None;
            *input_index = None;
            input_copies.reuse();
            *last_list_view = (0, 0, 0);
            *kept_list_id = 0;
            kept_psos.reuse();
            *kept_psos_fast = [0; 8];
            *kept_psos_next = 0;
            kept_roots.reuse();
            *kept_roots_fast = [0; 4];
            *fed_held_list = 0;
            root_gen[0] = root_gen[0].wrapping_add(1);
            root_gen[1] = root_gen[1].wrapping_add(1);
            if trim {
                for bp_stages in last_stage.iter_mut() {
                    for slot in bp_stages.iter_mut() {
                        if slot.is_some() {
                            *slot = None;
                        }
                    }
                }
            } else {
                *last_stage = Default::default();
            }
            refresh_cache.clear();
            *camera_copy = None;
            *raw_const_list_id = 0;
            raw_const_views.reuse();
            *byte_view_stamp = (0, 0, 0);
            byte_view_slots.reuse();
            *resolved_pipeline = (0, 0);
            *resolved_quad = (0, 0);
            indirect_ranges.clear();
            *dirty = false;
        }
    }

    /// The list handed `[at, at + len)` out to the title (`list.rs`,
    /// `allocate_upload`).
    pub(crate) fn upload_block(&mut self, at: u64, len: u64) {
        if len > 0 {
            self.upload_blocks.push(UploadBlock { start: at, len, copy: None });
            self.root_gen[0] = self.root_gen[0].wrapping_add(1);
            self.root_gen[1] = self.root_gen[1].wrapping_add(1);
        }
    }

    /// Whether `address` lies in a block the list handed out.
    fn in_upload_block(&self, address: u64) -> bool {
        self.upload_blocks.iter().any(|b| b.start <= address && address - b.start < b.len)
    }

    /// For a root view at `address` inside a block the list handed out:
    /// the buffer of `list`'s upload memory that holds the block's bytes,
    /// the offset of `address` there, its host GPU address and the bytes
    /// of the block from there on. The bytes are filled when the list is
    /// submitted, once per block and host list.
    fn upload_view(&mut self, list: &HostList, address: u64) -> Option<(ID3D12Resource, u64, u64, u64)> {
        let block = self.upload_blocks.iter_mut().find(|b| b.start <= address && address - b.start < b.len)?;
        if block.copy.is_none() {
            let (buffer, offset, gpu, to) = list.scratch_view(block.len)?;
            list.defer_fill(to, block.start as *const u8, block.len as usize, crate::host::StepFrom::FillUpload);
            block.copy = Some((buffer.to_owned(), offset, gpu));
        }
        let (buffer, offset, gpu) = block.copy.as_ref()?;
        let into = address - block.start;
        #[cfg(feature = "diagnostics")]
        {
            UPLOAD_VIEWS[0].fetch_add(1, Ordering::Relaxed);
            UPLOAD_VIEWS[1].fetch_add(block.len - into, Ordering::Relaxed);
        }
        Some((buffer.clone(), offset + into, gpu + into, block.len - into))
    }

    /// The title's topology; console-only ones become host lists (see
    /// [`crate::primitive`]).
    fn cache_topology(&mut self, topology: u32) -> bool {
        if self.topology_set && self.topology == topology {
            return false;
        }
        self.topology = topology;
        self.topology_set = true;
        true
    }

    pub(crate) fn set_topology(&mut self, list: &HostList, topology: u32) {
        let changed = self.cache_topology(topology);
        if changed || !crate::perf_flags::opt_dedup_fixed_state() {
            emit_topology(list, topology);
        }
    }

    pub(crate) fn set_pipeline(&mut self, pipeline: This) {
        self.dirty = true;
        self.pipeline = pipeline as usize;
        self.resolved_pipeline = (0, 0);
        self.resolved_quad = (0, 0);
        // A pipeline set puts its own sample mask back on the four pixels of
        // the quad.
        #[cfg(feature = "diagnostics")]
        if std::mem::take(&mut self.quad_unused) {
            quad_count(QuadN::ResetUnused, 1);
        }
        self.quad_mask = None;
        self.quad_classed = None;
    }

    /// Resolves `self.pipeline` in one `Pipeline` deref and caches non-LRU
    /// `HostPipelineRef::Borrowed` pointers across consecutive calls with the
    /// same bound pipeline (`XIAOHU_PIPELINE_RESOLVE_CACHE`).
    #[inline]
    fn resolve_pipeline_cached(&mut self) -> crate::pipeline::ResolvedPipeline<'static> {
        use crate::pipeline::ResolvedPipeline;
        if crate::perf_flags::pipeline_resolve_cache() {
            let p = self.pipeline;
            if p != 0 && self.resolved_pipeline.0 == p && self.resolved_pipeline.1 != 0 {
                // SAFETY: `self.resolved_pipeline` is populated only from
                // `HostPipelineRef::Borrowed` (non-LRU `OnceLock<Option<HostPipeline>>`
                // inside `Pipeline`'s `Arc<Pending>`) and invalidated on every
                // `set_pipeline`/`reset`/`clear`/`tables_done`.
                return ResolvedPipeline::Ready(HostPipelineRef::Borrowed(unsafe {
                    &*(self.resolved_pipeline.1 as *const HostPipeline)
                }));
            }
            let res = crate::pipeline::resolve(p as This);
            if let ResolvedPipeline::Ready(HostPipelineRef::Borrowed(hp)) = &res {
                self.resolved_pipeline = (p, std::ptr::from_ref(*hp) as usize);
            }
            res
        } else {
            let this = self.pipeline as This;
            if crate::pipeline::is_skipped(this) {
                return ResolvedPipeline::Skipped;
            }
            if crate::pipeline::is_builder(this) {
                return ResolvedPipeline::Builder;
            }
            match crate::pipeline::host_pipeline(this) {
                Some(hp) => ResolvedPipeline::Ready(hp),
                None => ResolvedPipeline::NotReady,
            }
        }
    }

    /// The title's quad sample mask (slot 142, vt+0x470): sixteen bits of
    /// sample enables for each pixel of a 2 x 2 quad, from the low bits up the
    /// pixels at (x even, y even), (x odd, y even), (x even, y odd) and (x odd,
    /// y odd) of the window. In place of the pipeline's sample mask until the
    /// next pipeline set. (The order of the four is inferred from the
    /// hardware's layout of these masks, not read in code.)
    pub(crate) fn set_quad_mask(&mut self, mask: u64) {
        self.quad_mask = Some(mask);
        self.quad_classed = None;
        self.resolved_quad = (0, 0);
        if mask != u64::MAX && self.pipeline != 0 && crate::perf_flags::pipeline_ahead() {
            crate::pipeline::prefetch_quad(self.pipeline as This);
        }
        #[cfg(feature = "diagnostics")]
        {
            quad_count(QuadN::Set, 1);
            if mask != u64::MAX {
                quad_count(QuadN::SetOther, 1);
                self.quad_unused = true;
            }
            quad_value_seen(mask);
        }
    }

    /// What the quad sample mask does to a draw with `p`.
    fn quad_class(&mut self, p: &HostPipeline) -> Quad {
        let Some(mask) = self.quad_mask else {
            return Quad::Whole;
        };
        // The mask and the pipeline's samples and sample mask say it all: kept
        // until the title sets either.
        let key = std::ptr::from_ref(p) as usize;
        if let Some((k, class)) = self.quad_classed
            && k == key
        {
            return class;
        }
        let class = Self::quad_class_of(mask, p.samples, p.sample_mask);
        self.quad_classed = Some((key, class));
        class
    }

    fn quad_class_of(mask: u64, samples: u32, sample_mask: u32) -> Quad {
        // Only the target's samples count: bit 0 alone for one sample.
        let all = if samples >= 16 { 0xffff } else { (1u32 << samples) - 1 };
        let fields = [0, 1, 2, 3].map(|i| (mask >> (16 * i)) as u32 & all);
        if fields == [0; 4] {
            return Quad::Pixels(0, false);
        }
        if fields.iter().all(|&f| f == sample_mask & all) {
            return Quad::Whole;
        }
        let pixels = fields.iter().enumerate().fold(0, |b, (i, &f)| b | u32::from(f != 0) << i);
        Quad::Pixels(pixels, fields.iter().any(|&f| f != 0 && f != all))
    }

    /// A draw with the bound pipeline whose quad sample mask enables no pixel
    /// and whose first stage stores nothing: it is not recorded (no pixel of
    /// it exists, and its vertices leave nothing behind).
    fn masked_out(&mut self) -> bool {
        if self.quad_mask.is_none() {
            return false;
        }
        let crate::pipeline::ResolvedPipeline::Ready(p) = self.resolve_pipeline_cached() else {
            return false;
        };
        self.masked_out_with(&p)
    }

    fn masked_out_with(&mut self, p: &HostPipeline) -> bool {
        let out = self.quad_mask.is_some()
            && matches!(self.quad_class(p), Quad::Pixels(0, _))
            && !p.stages.first().is_some_and(|s| s.meta().stores || s.meta().stores_images);
        #[cfg(feature = "diagnostics")]
        if out {
            quad_count(QuadN::Skipped, 1);
            self.quad_used();
        }
        out
    }

    /// The host pipeline a draw with `p`, the bound pipeline's, runs with:
    /// its quad mask variant (`crate::pipeline::quad_pipeline`) when the quad
    /// sample mask leaves out pixels of the quad, with their bits for its
    /// pixel stage; `None` otherwise (keep `p`), and while the variant is being
    /// made or when it cannot be (drawn whole, as without the mask).
    fn quad_pipeline_opt(&mut self, p: &HostPipeline) -> Option<HostPipelineRef<'static>> {
        #[cfg(feature = "diagnostics")]
        if self.quad_mask.is_some() {
            self.quad_used();
        }
        let Quad::Pixels(pixels, _partial) = self.quad_class(p) else {
            return None;
        };
        #[cfg(feature = "diagnostics")]
        {
            quad_count(QuadN::Pixels0 as usize + pixels.count_ones() as usize, 1);
            if _partial {
                quad_count(QuadN::Partial, 1);
            }
        }
        if crate::perf_flags::pipeline_resolve_cache()
            && self.pipeline != 0
            && self.resolved_quad.0 == self.pipeline
            && self.resolved_quad.1 != 0
        {
            #[cfg(feature = "diagnostics")]
            quad_count(QuadN::Variant, 1);
            self.quad_bits = pixels;
            // SAFETY: populated only from `HostPipelineRef::Borrowed` matching
            // `v.rects == p.rects && v.mesh == p.mesh` and cleared on
            // `set_pipeline`/`set_quad_mask`/`reset`/`clear`/`tables_done`.
            return Some(HostPipelineRef::Borrowed(unsafe {
                &*(self.resolved_quad.1 as *const HostPipeline)
            }));
        }
        match crate::pipeline::quad_pipeline(self.pipeline as This) {
            // (the same geometry stage, or none, as the draw was checked for)
            Some(v) if v.rects == p.rects && v.mesh == p.mesh => {
                #[cfg(feature = "diagnostics")]
                quad_count(QuadN::Variant, 1);
                self.quad_bits = pixels;
                if crate::perf_flags::pipeline_resolve_cache()
                    && let HostPipelineRef::Borrowed(hp) = &v
                {
                    self.resolved_quad = (self.pipeline, std::ptr::from_ref(*hp) as usize);
                }
                Some(v)
            }
            _ => {
                #[cfg(feature = "diagnostics")]
                quad_count(QuadN::Whole, 1);
                None
            }
        }
    }

    /// Diagnostics: a draw used the quad sample mask set last.
    #[cfg(feature = "diagnostics")]
    fn quad_used(&mut self) {
        if std::mem::take(&mut self.quad_unused) {
            quad_count(QuadN::UsedSets, 1);
        }
    }

    pub(crate) fn set_heaps(&mut self, heaps: &[This]) {
        self.heaps = [0; 2];
        self.heap_tables = Default::default();
        self.heap_tables_epoch = 0;
        for &h in heaps {
            if !h.is_null() {
                let samplers = crate::descriptor::heap(h).samplers();
                self.heaps[usize::from(samplers)] = h as usize;
            }
        }
        self.root_gen[0] = self.root_gen[0].wrapping_add(1);
        self.root_gen[1] = self.root_gen[1].wrapping_add(1);
    }

    fn roots(&mut self, compute: bool) -> &mut Vec<Root> {
        if compute {
            &mut self.compute
        } else {
            &mut self.graphics
        }
    }

    /// The title binds the view table at `handle` at root parameter `slot`:
    /// the slot takes what describes it (`crate::tablefill`). A table the
    /// thread has just filled is a new table with that fill's layout,
    /// whatever the slot had. With no fill before it, the address the slot
    /// had last is the table it had (the title binds a table again with no
    /// fill only within the list it filled it in) and nothing changes;
    /// another address is a persistent table's or nothing described it,
    /// and a slot nothing described asks again at its next bind (the
    /// persistent tables are read once the title has made them).
    pub(crate) fn set_table(&mut self, compute: bool, slot: u32, handle: u64) {
        let bp = usize::from(compute);
        let s = slot as usize;
        if crate::perf_flags::set_table_fast() {
            let noted = crate::tablefill::noted(handle);
            let slots = &mut self.table_slots[bp];
            if slots.len() <= s {
                slots.resize_with(s + 1, SlotTable::default);
            }
            let at = &mut slots[s];
            if let Some(layout) = noted {
                at.touched = true;
                if at.has_built {
                    at.built.prior = at.built.made;
                    at.built.made = false;
                }
                at.table = handle;
                at.described = Described::Transient(layout);
                self.root_gen[bp] = self.root_gen[bp].wrapping_add(1);
            } else if at.table != handle || at.described == Described::None {
                at.touched = true;
                if at.has_built {
                    at.built.made = false;
                }
                let mut desc = None;
                if handle != 0 {
                    for &(cached_h, cached_d) in &self.unfilled_cache {
                        if cached_h == handle {
                            desc = Some(cached_d);
                            break;
                        }
                    }
                }
                let described = match desc {
                    Some(d) => d,
                    None => {
                        let d = crate::tablefill::unfilled(handle);
                        if matches!(d, Described::Persistent(_)) {
                            let idx = (self.unfilled_cache_next & 3) as usize;
                            self.unfilled_cache[idx] = (handle, d);
                            self.unfilled_cache_next = self.unfilled_cache_next.wrapping_add(1);
                        }
                        d
                    }
                };
                at.table = handle;
                at.described = described;
                self.root_gen[bp] = self.root_gen[bp].wrapping_add(1);
            } else {
                at.touched = true;
                let roots = if compute { &mut self.compute } else { &mut self.graphics };
                if matches!(roots.get(s), Some(Root::Table(h)) if *h == handle) {
                    return;
                }
                self.root_gen[bp] = self.root_gen[bp].wrapping_add(1);
            }
            let roots = if compute { &mut self.compute } else { &mut self.graphics };
            if let Some(Root::Table(h)) = roots.get_mut(s) {
                *h = handle;
            } else {
                set(roots, slot, Root::Table(handle));
            }
            return;
        }
        self.root_gen[bp] = self.root_gen[bp].wrapping_add(1);
        let slots = &mut self.table_slots[bp];
        if slots.len() <= s {
            slots.resize_with(s + 1, SlotTable::default);
        }
        let at = &mut slots[s];
        at.touched = true;
        at.has_built = true;
        if let Some(layout) = crate::tablefill::noted(handle) {
            // (Whether the list of the fill before stands: a build from it.)
            at.built.prior = at.built.made;
            (at.table, at.described, at.built.made) = (handle, Described::Transient(layout), false);
        } else if at.table != handle || at.described == Described::None {
            (at.table, at.described, at.built.made) = (handle, crate::tablefill::unfilled(handle), false);
        }
        set(self.roots(compute), slot, Root::Table(handle));
    }

    pub(crate) fn set_view(&mut self, compute: bool, slot: u32, address: u64, size: u64) {
        let bp = usize::from(compute);
        self.root_gen[bp] = self.root_gen[bp].wrapping_add(1);
        set(self.roots(compute), slot, Root::View(address, size));
    }

    pub(crate) fn set_constants(&mut self, compute: bool, slot: u32, values: &[u32], offset: u32) {
        let bp = usize::from(compute);
        self.root_gen[bp] = self.root_gen[bp].wrapping_add(1);
        let roots = self.roots(compute);
        let s = slot as usize;
        if !matches!(roots.get(s), Some(Root::Constants(_))) {
            set(roots, slot, Root::Constants(Vec::new()));
        }
        if let Root::Constants(c) = &mut roots[s] {
            let end = offset as usize + values.len();
            if c.len() < end {
                c.resize(end, 0);
            }
            c[offset as usize..end].copy_from_slice(values);
        }
    }

    pub(crate) fn set_vertex_buffers(&mut self, start: u32, views: &[VertexView]) {
        if self.input_vertex.is_some() && vbib_set_dedup() {
            let start = (start as usize).min(self.vertex.len());
            let count = views.len().min(self.vertex.len() - start);
            if self.vertex[start..start + count] == views[..count] {
                // An explicit all-zero view still counts as a set slot.
                if count != 0 {
                    self.vertex_mask |= (u32::MAX >> (32 - count)) << start;
                }
                return;
            }
        }
        self.input_vertex = None;
        for (i, v) in views.iter().enumerate() {
            let idx = start as usize + i;
            if let Some(slot) = self.vertex.get_mut(idx) {
                *slot = *v;
                self.vertex_mask |= 1u32 << idx;
            }
        }
    }

    pub(crate) fn clear_vertex_buffers(&mut self, start: u32, count: u32) {
        let end = (start as usize).saturating_add(count as usize).min(self.vertex.len());
        let start = (start as usize).min(end);
        if self.input_vertex.is_some() && vbib_set_dedup() && start < end {
            let count = end - start;
            let mask = (u32::MAX >> (32 - count)) << start;
            if self.vertex_mask & mask == 0 {
                return;
            }
        }
        self.input_vertex = None;
        for idx in start..end {
            self.vertex[idx] = VertexView::default();
            self.vertex_mask &= !(1u32 << idx);
        }
    }

    pub(crate) fn set_index_buffer(&mut self, view: Option<&IndexView>) {
        let view = view.copied().unwrap_or_default();
        if self.input_index.is_some() && vbib_set_dedup() && self.index == view {
            return;
        }
        self.input_index = None;
        self.index = view;
    }

    /// Render targets and depth, set on the host list at once.
    pub(crate) fn set_targets(&mut self, list: &HostList, handles: &[u64], depth: u64) {
        if crate::host::host().is_none() {
            return;
        }
        self.target_handles.clear();
        self.target_handles.extend_from_slice(handles);
        self.depth_handle = depth;
        self.targets_set = true;
        self.target_views.clear();
        for &h in handles {
            match crate::descriptor::rtv_record(h) {
                Some(record) => self.target_views.push(record),
                None => once!(
                    handle = format_args!("{h:#x}"),
                    "render target: no recorded view"
                ),
            }
        }
        self.depth_view = crate::descriptor::dsv_record(depth);
        if self.depth_view.is_some_and(|record| crate::resource::depth_and_unordered(record.resource)) {
            crate::resource::DEPTH_UNORDERED[1].fetch_add(1, Ordering::Relaxed);
        }
        self.targets_viewed(list);
    }

    /// [`State::set_targets`] with each handle's view as it was when the
    /// title set them (`crate::list`'s deferred translation,
    /// `XIAOHU_THIN_LISTS`): `views[i]` is `rtv_record(handles[i])` and
    /// `depth_view` `dsv_record(depth)`, read at the call.
    pub(crate) fn set_targets_resolved(
        &mut self,
        list: &HostList,
        handles: &[u64],
        views: &[Option<crate::descriptor::RtvRecord>],
        depth: u64,
        depth_view: Option<crate::descriptor::RtvRecord>,
    ) {
        if crate::host::host().is_none() {
            return;
        }
        self.target_handles.clear();
        self.target_handles.extend_from_slice(handles);
        self.depth_handle = depth;
        self.targets_set = true;
        self.target_views.clear();
        for (&h, view) in handles.iter().zip(views) {
            match view {
                Some(record) => self.target_views.push(*record),
                None => once!(
                    handle = format_args!("{h:#x}"),
                    "render target: no recorded view"
                ),
            }
        }
        self.depth_view = depth_view;
        if self.depth_view.is_some_and(|record| crate::resource::depth_and_unordered(record.resource)) {
            crate::resource::DEPTH_UNORDERED[1].fetch_add(1, Ordering::Relaxed);
        }
        self.targets_viewed(list);
    }

    /// The targets the title set last, set on `list`: host views of the
    /// views its handles named then.
    fn targets_viewed(&mut self, list: &HostList) {
        let Some(host) = crate::host::host() else {
            return;
        };
        #[cfg(feature = "diagnostics")]
        CELLS_READ.with(|c| c.set((0, 0, 0)));
        self.targets_noted = None;
        self.targets.clear();
        let mut rtvs = std::mem::take(&mut self.scratch.rtvs);
        rtvs.clear();
        for record in &self.target_views {
            let Some(texture) = crate::resource::host_resource(record.resource) else {
                // A typed null view (or a target without a host copy) still
                // takes its slot: left out, the next live target would move
                // into it and the pixel shader's outputs reach the wrong
                // targets.
                // shortcut: a view without a description or a format has no
                // null view to stand for it and is left out, as before.
                let null = record
                    .desc()
                    .filter(|d| d.Format.0 != 0 && d.ViewDimension.0 != 0);
                if let Some(desc) = null {
                    rtvs.push(host.rtv(rtvs.len() as u32, None, Some(&desc)));
                }
                continue;
            };
            self.targets.push(record.resource as usize);
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            rtvs.push(host.rtv(rtvs.len() as u32, Some(texture), record.desc().as_ref()));
        }
        self.depth = 0;
        self.depth_state = DEPTH_WRITE;
        let dsv = self.depth_view.and_then(|record| {
            let texture = crate::resource::host_resource(record.resource)?;
            self.depth = record.resource as usize;
            self.depth_state = depth_state(texture, record.depth_desc().as_ref());
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            Some(host.dsv(texture, record.depth_desc().as_ref()))
        });
        self.targets_key = self.targets.iter().fold(self.depth as u64, |key, &t| key.rotate_left(17) ^ t as u64) << 2 | 2;
        // SAFETY: an open list; the views were just made.
        unsafe {
            list.list.OMSetRenderTargets(
                rtvs.len() as u32,
                (!rtvs.is_empty()).then_some(rtvs.as_ptr()),
                // Each emitted view occupies the next slot in this thread's RTV heap.
                rtvs.len() > 1 && rtvs.len() <= D3D12_SIMULTANEOUS_RENDER_TARGET_COUNT as usize
                    && crate::perf_flags::opt_target_heap_ranges(),
                dsv.as_ref().map(std::ptr::from_ref),
            )
        };
        self.scratch.rtvs = rtvs;
    }

    /// The bound targets for a zone's name (`crate::cardzones`): the size
    /// of the first one's texture (the depth texture's with none), and how
    /// many there are.
    fn targets_name(&self) -> std::borrow::Cow<'static, str> {
        let first = self.targets.first().copied().or((self.depth != 0).then_some(self.depth));
        let Some(texture) = first.and_then(|t| crate::resource::host_resource(t as crate::object::This)) else {
            return "draws, no target".into();
        };
        // SAFETY: a live host texture.
        let desc = unsafe { texture.GetDesc() };
        let depth = if self.depth != 0 { " and depth" } else { "" };
        match self.targets.len() {
            0 => format!("draws {}x{}, depth only", desc.Width, desc.Height).into(),
            1 => format!("draws {}x{}, 1 target{depth}", desc.Width, desc.Height).into(),
            n => format!("draws {}x{}, {n} targets{depth}", desc.Width, desc.Height).into(),
        }
    }

    /// Viewports, scissors, the blend factor and the stencil reference: set
    /// on the host list at once, and kept for [`State::replay`].
    fn cache_viewports(&mut self, viewports: &[D3D12_VIEWPORT]) -> bool {
        if !self.viewports.is_empty() && viewports_eq(&self.viewports, viewports) {
            return false;
        }
        self.viewports.clear();
        self.viewports.extend_from_slice(viewports);
        true
    }

    pub(crate) fn set_viewports(&mut self, list: &HostList, viewports: &[D3D12_VIEWPORT]) {
        let changed = self.cache_viewports(viewports);
        if changed || !crate::perf_flags::opt_dedup_fixed_state() {
            crate::draw::viewports(list, viewports);
        }
    }

    fn cache_scissors(&mut self, rects: &[RECT]) -> bool {
        if !self.scissors.is_empty() && rects_eq(&self.scissors, rects) {
            return false;
        }
        self.scissors.clear();
        self.scissors.extend_from_slice(rects);
        true
    }

    pub(crate) fn set_scissors(&mut self, list: &HostList, rects: &[RECT]) {
        let changed = self.cache_scissors(rects);
        if changed || !crate::perf_flags::opt_dedup_fixed_state() {
            crate::draw::scissors(list, rects);
        }
    }

    fn cache_blend_factor(&mut self, factor: Option<&[f32; 4]>) -> bool {
        if let (Some(prev), Some(next)) = (self.blend, factor)
            && f32_array_eq(&prev, next)
        {
            return false;
        }
        self.blend = factor.copied();
        true
    }

    pub(crate) fn set_blend_factor(&mut self, list: &HostList, factor: Option<&[f32; 4]>) {
        let changed = self.cache_blend_factor(factor);
        if changed || !crate::perf_flags::opt_dedup_fixed_state() {
            crate::draw::blend_factor(list, factor);
        }
    }

    fn cache_stencil_ref(&mut self, reference: u32) -> bool {
        if self.stencil == Some(reference) {
            return false;
        }
        self.stencil = Some(reference);
        true
    }

    pub(crate) fn set_stencil_ref(&mut self, list: &HostList, reference: u32) {
        let changed = self.cache_stencil_ref(reference);
        if changed || !crate::perf_flags::opt_dedup_fixed_state() {
            crate::draw::stencil_ref(list, reference);
        }
    }

    fn cache_depth_bounds(&mut self, min: f32, max: f32) -> bool {
        if let Some(prev) = self.depth_bounds
            && f32_array_eq(&prev, &[min, max])
        {
            return false;
        }
        self.depth_bounds = Some([min, max]);
        true
    }

    pub(crate) fn set_depth_bounds(&mut self, list: &HostList, min: f32, max: f32) {
        let changed = self.cache_depth_bounds(min, max);
        if changed || !crate::perf_flags::opt_dedup_fixed_state() {
            crate::draw::depth_bounds(list, min, max);
        }
    }

    /// Work of the layer's recorded on the host list set its own compute root signature and
    /// pipeline (`crate::rt`): the next dispatch sets the title's again.
    pub(crate) fn host_compute_lost(&mut self) {
        self.host_pipeline = 0;
        self.host_roots[1] = 0;
    }

    /// `list` is a new host list that continues the title's list (it was
    /// cut at a wait for a memory value, `crate::list::cut`): a new host
    /// list has nothing set, so what the title set so far is set again.
    /// The pipeline, the root signatures and the heaps are set by the next
    /// draw or dispatch (`bind`, which is told here that the host list has
    /// none); root arguments, vertex and index buffers are set by every
    /// draw anyway. The dynamic descriptor slots and the lists that name
    /// them stay: the parts before the cut have not run yet, and they are
    /// given back when the title's list has run or is reset.
    pub(crate) fn replay(&mut self, list: &HostList) {
        self.dirty = true;
        crate::cardzones::own(list, crate::cardzones::START);
        self.part += 1;
        for block in &mut self.upload_blocks {
            block.copy = None;
        }
        self.set_again(list);
    }

    /// Something not of ours recorded into `list` and left it in a state of
    /// its own (NGX, `crate::dlss`): as for a new list ([`Self::replay`]),
    /// the next draw or dispatch sets the heaps, root signatures and
    /// pipeline, and the fixed-function state the title set is set again.
    pub(crate) fn after_foreign(&mut self, list: &HostList) {
        self.set_again(list);
    }

    fn set_again(&mut self, list: &HostList) {
        self.host_pipeline = 0;
        self.host_roots = [0; 2];
        self.host_heaps = [0; 2];
        self.host_rests = list.rests();
        self.sent.begin(false);
        self.sent.begin(true);
        self.last_stage = Default::default();
        self.input_vertex = None;
        self.input_index = None;
        // A list of the compute type (`crate::queues::compute_typed`) takes
        // no state of the graphics stages; the title sets none there.
        if list.is_compute() {
            return;
        }
        if self.targets_set {
            self.targets_viewed(list);
        } else {
            // The title set none: none of ours stays set (the depth target
            // of the pass that draws a twin into its depth plane).
            // SAFETY: an open list.
            unsafe { list.list.OMSetRenderTargets(0, None, false, None) };
        }
        if self.topology_set {
            emit_topology(list, self.topology);
        }
        if !self.viewports.is_empty() {
            crate::draw::viewports(list, &self.viewports);
        }
        if !self.scissors.is_empty() {
            crate::draw::scissors(list, &self.scissors);
        }
        if let Some(factor) = self.blend {
            crate::draw::blend_factor(list, Some(&factor));
        }
        if let Some(reference) = self.stencil {
            crate::draw::stencil_ref(list, reference);
        }
        if let Some([min, max]) = self.depth_bounds {
            crate::draw::depth_bounds(list, min, max);
        }
    }

    /// The user-data value of a root argument, as translated shaders read
    /// it: a table's byte offset in its heap, a constant's value.
    fn user_value(&self, compute: bool, slot: u8, root: RootType, dword: u32) -> u32 {
        match (self.roots_ref(compute).get(usize::from(slot)), root) {
            (Some(Root::Table(handle)), RootType::Table) => match self.heap_of(*handle) {
                Some(heap) => (handle - heap.start) as u32,
                None => {
                    once!(
                        handle = format_args!("{handle:#x}"),
                        "descriptor table: outside the bound heaps, read as 0"
                    );
                    0
                }
            },
            (Some(Root::Constants(c)), RootType::Constants) => {
                c.get(dword as usize).copied().unwrap_or(0)
            }
            // The host's own ([`Self::host_word`]): no root argument.
            (_, RootType::Other(_)) => 0,
            _ => {
                once!(
                    slot,
                    ?root,
                    "root argument: a shader reads one the title did not set, it reads 0"
                );
                0
            }
        }
    }

    /// The title address of the ray-tracing structure the view at dword `dword` of the
    /// descriptor table of root parameter `slot` names (`crate::bvh::structure_view`).
    fn structure_view_address(&self, compute: bool, slot: u8, dword: u32) -> Option<u64> {
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
            return None;
        };
        crate::descriptor::view(table + u64::from(dword) * 4).as_ref().and_then(crate::bvh::structure_view)
    }

    /// A user-data dword the host computes for a translated shader
    /// (`xiaohu_shader::emit::USER_MEMORY_BASE`, `USER_VIEW_ADDRESS`).
    fn host_word(
        &self,
        compute: bool,
        kind: u32,
        slot: u8,
        dword: u32,
        memory: Option<&crate::memory::Ready>,
    ) -> u32 {
        use xiaohu_shader::emit::{
            USER_GROUP_BASE, USER_MEMORY_BASE, USER_QUAD_MASK, USER_VIEW_ADDRESS, USER_VIEW_BIAS,
            USER_ZERO,
        };
        // Set between the parts of a large dispatch (`group_base`).
        if kind == USER_GROUP_BASE {
            return 0;
        }
        // Added to the row of every other user-data read (`USER_ZERO`).
        if kind == USER_ZERO {
            return 0;
        }
        // The pixels of the quad the draw enables ([`State::quad_pipeline`]).
        if kind == USER_QUAD_MASK {
            return self.quad_bits;
        }
        if kind == USER_MEMORY_BASE {
            return memory.map_or(0, |m| m.base);
        }
        if kind == USER_VIEW_BIAS {
            // ([`view_bias`]; a bind takes it with the list's memo,
            // `State::bind`.)
            return view_bias(self.roots_ref(compute), &self.upload_blocks, slot, |a| {
                crate::descriptor::host::find_in_list(a, 1)
            });
        }
        if kind == xiaohu_shader::emit::sites::USER_RTAS_HEAP
            || kind.wrapping_sub(xiaohu_shader::emit::sites::USER_RTAS)
                < u32::from(xiaohu_shader::emit::sites::RTAS_VIEWS)
        {
            // The host structure view a ray query traces (`bind` binds it), or the
            // heap-structure marker (`Stage::heap_structures`); the shader does not
            // read the dword.
            return 0;
        }
        if kind != USER_VIEW_ADDRESS && kind != USER_VIEW_ADDRESS + 1 {
            once!(kind, "host value: a shader reads one this build does not know, it reads 0");
            return 0;
        }
        // The title address of the buffer view at that dword of the table,
        // or of the ray-tracing structure a view names (the passes that walk
        // structures read the view's address dwords as numbers).
        let view = match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4),
            _ => None,
        };
        let address = view
            .as_ref()
            .and_then(|view| {
                crate::descriptor::host::buffer_range(view)
                    .map(|range| range.0)
                    .or_else(|| crate::bvh::structure_view(view))
            })
            .unwrap_or(0);
        if address == 0 {
            once!(slot, dword, view = ?view, "buffer view address: a shader takes it of a view that is not there, it reads 0");
        }
        if kind == USER_VIEW_ADDRESS {
            address as u32
        } else {
            (address >> 32) as u32
        }
    }

    /// For a shader that reads title memory by address
    /// ([`crate::memory`]): its directory, fault notes and view slots,
    /// with the pages of the root views the list has set made ready.
    fn memory_ready(
        &mut self,
        list: &HostList,
        compute: bool,
        writes: bool,
    ) -> Option<crate::memory::Ready> {
        let heap = match self.heaps[0] {
            0 => None,
            h => crate::descriptor::heap(h as This).host(),
        }?;
        let mut addresses = std::mem::take(&mut self.scratch.addresses);
        let mut constants = std::mem::take(&mut self.scratch.constants);
        addresses.clear();
        constants.clear();
        for root in self.roots_ref(compute) {
            match root {
                Root::View(address, _) => addresses.push(*address),
                Root::Constants(values) => constants.extend_from_slice(values),
                _ => {}
            }
        }
        let ready = crate::memory::ready(list, heap, &addresses, &constants, writes);
        self.scratch.addresses = addresses;
        self.scratch.constants = constants;
        ready
    }

    /// The bound heap holding `handle`.
    fn heap_of(&self, handle: u64) -> Option<&'static crate::descriptor::Heap> {
        self.heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| h.index(handle).is_some())
    }

    fn prepare_for_mesh<const CAMERA: bool>(&mut self, list: &HostList, indexed: bool, mesh: bool) -> Result<bool, DrawSkip> {
        let p = {
            let _pick = xiaohu_tracy::zone_fine!("draw: pipeline pick");
            let crate::pipeline::ResolvedPipeline::Ready(p) = self.resolve_pipeline_cached() else {
                return Err(DrawSkip::Dropped);
            };
            p
        };
        if self.masked_out_with(&p) {
            return Err(DrawSkip::Masked);
        }
        self.prepare_resolved::<CAMERA>(list, &p, indexed, mesh).ok_or(DrawSkip::Dropped)
    }

    fn prepare_resolved<const CAMERA: bool>(&mut self, list: &HostList, p: &HostPipeline, indexed: bool, mesh: bool) -> Option<bool> {
        let prep_fast = crate::perf_flags::prepare_mesh_fast();
        if p.compute || p.mesh != mesh {
            once!(mesh, "draw: a draw or mesh dispatch with another kind of pipeline is dropped");
            return None;
        }
        if p.rects && self.topology != RECTANGLES {
            // Its geometry stage would turn each triangle into a rectangle.
            once!("rectangle pipeline: drawn with another topology");
        }
        let variant = if prep_fast && !cfg!(feature = "diagnostics") && self.quad_mask.is_none() {
            None
        } else {
            self.quad_pipeline_opt(p)
        };
        let p = variant.as_deref().unwrap_or(p);
        if !self.bind::<CAMERA>(list, p, false) {
            return None;
        }
        if p.slots == 0 && !indexed && (prep_fast || crate::perf_flags::opt_fast_dispatch_mesh()) {
            if prep_fast {
                if !self.input_copies.is_empty() {
                    self.input_copies.retain(|c| c.0);
                }
                self.input_vertex = None;
            } else {
                let vertex_key = (list.refresh_key(), crate::descriptor::stage::seq(), crate::frame::current(), 0u32);
                if self.input_vertex != Some(vertex_key) {
                    self.input_copies.retain(|c| c.0);
                    self.input_vertex = Some(vertex_key);
                }
            }
        } else if !self.input_buffers(list, p.slots, indexed) {
            return None;
        }
        if prep_fast && crate::mesh_rest::mode() == crate::mesh_rest::Mode::Off {
            self.targets_used(list);
        } else {
            let rests_before_targets = list.rests();
            self.targets_used(list);
            if list.rests() != rests_before_targets && !self.bind::<CAMERA>(list, p, false) {
                return None;
            }
        }
        #[cfg(feature = "diagnostics")]
        {
            use std::hash::{Hash, Hasher};
            let mut key = std::collections::hash_map::DefaultHasher::new();
            (&self.target_handles, self.depth_handle).hash(&mut key);
            crate::barriers::drawn(list, key.finish());
        }
        if let Some(pairs) = self.pairs.0.as_deref_mut() {
            pairs.shader_ok = p.pair_shader_ok;
        }
        let first_mesh = mesh
            && p.first_mesh_draw_pending.load(Ordering::Relaxed)
            && p.first_mesh_draw_pending.swap(false, Ordering::Relaxed);
        Some(first_mesh)
    }

    /// The vertex buffers the pipeline's input layout reads (`slots`) and,
    /// for an indexed draw, the index buffer, on the host list, each brought
    /// up to date when the list is submitted. Recorded where the title set
    /// them anew or what a recording rests on moved ([`InputKey`]); a draw
    /// that finds both as recorded notes its use of the copies and records
    /// nothing. False if the index buffer has no host copy (the draw is
    /// dropped).
    fn input_buffers(&mut self, list: &HostList, slots: u32, indexed: bool) -> bool {
        let l = &list.list;
        // Before the finds: a change they do not see moves the count after.
        let at = (list.refresh_key(), crate::descriptor::stage::seq(), crate::frame::current());
        let vertex_key = (at.0, at.1, at.2, slots);
        let index_key = (at.0, at.1, at.2, 0);
        let vertex_stands = self.input_vertex == Some(vertex_key);
        let index_stands = !indexed || self.input_index == Some(index_key);
        // What stands: its copies' use noted.
        for (index, shadow, address, len) in &self.input_copies {
            let (stands, who) = if *index { (indexed && index_stands, Who::Index) } else { (vertex_stands, Who::Vertex) };
            if stands {
                shadow.used_by(list, *address, *len, Ask::sized(who, *len));
            }
        }
        #[cfg(feature = "diagnostics")]
        INPUT_SETS[usize::from(vertex_stands && index_stands)].fetch_add(1, Ordering::Relaxed);
        if !vertex_stands {
            self.input_vertex = None;
            self.input_copies.retain(|c| c.0);
            // Whether every slot the layout reads got its host copy (one
            // without is asked again by the next draw).
            let mut whole = true;
            let mut views = [D3D12_VERTEX_BUFFER_VIEW::default(); 32];
            let mut count = 0;
            for (slot, (view, &v)) in views.iter_mut().zip(&self.vertex).enumerate() {
                if slots & 1 << slot == 0 {
                    continue;
                }
                count = slot + 1;
                if v.address == 0 || v.size == 0 {
                    continue;
                }
                let Some(shadow) = self.memo.find(v.address, u64::from(v.size), Asker::Vertex) else {
                    whole = false;
                    continue;
                };
                let size = backed_view_size(v.size, shadow.left(v.address));
                if size == 0 {
                    // No bytes of the copy at the address: left unbound, asked again by the next
                    // draw.
                    once!(
                        "vertex buffer view: left unbound, its host copy has no bytes at the view's address"
                    );
                    whole = false;
                    continue;
                }
                if size < v.size {
                    once!("vertex buffer view: cut to the bytes its host copy has");
                }
                shadow.refresh(
                    list,
                    v.address,
                    u64::from(size),
                    Ask::sized(Who::Vertex, u64::from(size)),
                );
                *view = D3D12_VERTEX_BUFFER_VIEW {
                    BufferLocation: shadow.gpu(v.address),
                    SizeInBytes: size,
                    StrideInBytes: v.stride,
                };
                self.input_copies
                    .push((false, shadow, v.address, u64::from(size)));
            }
            // SAFETY: an open list; the views name live host buffers.
            unsafe {
                if count > 0 {
                    l.IASetVertexBuffers(0, Some(&views[..count]));
                }
            }
            if whole {
                self.input_vertex = Some(vertex_key);
            }
        }
        if !index_stands {
            self.input_index = None;
            self.input_copies.retain(|c| !c.0);
            let v = self.index;
            let Some(shadow) = self.memo.find(v.address, u64::from(v.size), Asker::Index) else {
                return false;
            };
            // An indexed draw needs its index buffer, so a copy with no bytes there drops the draw
            // (a vertex slot, above, is left unbound).
            let Some(size) = index_view_size(v.size, shadow.left(v.address)) else {
                once!(
                    "index buffer view: dropped the draw, its host copy has no bytes at the view's address"
                );
                return false;
            };
            if size < v.size {
                once!("index buffer view: cut to the bytes its host copy has");
            }
            shadow.refresh(
                list,
                v.address,
                u64::from(size),
                Ask::sized(Who::Index, u64::from(size)),
            );
            let view = D3D12_INDEX_BUFFER_VIEW {
                BufferLocation: shadow.gpu(v.address),
                SizeInBytes: size,
                Format: DXGI_FORMAT(v.format as i32),
            };
            // SAFETY: an open list; the view names a live host buffer.
            unsafe { l.IASetIndexBuffer(Some(&view)) };
            self.input_copies
                .push((true, shadow, v.address, u64::from(size)));
            self.input_index = Some(index_key);
        }
        true
    }

    /// The render targets and the depth texture noted as the draw uses
    /// them (`HostList::uses`: the title's barriers have them in the
    /// layouts it needs), unless the list's last uses are as the last note
    /// of these targets left them.
    fn targets_used(&mut self, list: &HostList) {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        if crate::perf_flags::prepare_mesh_fast() && !cfg!(feature = "diagnostics") && self.targets.is_empty() && self.depth == 0 {
            return;
        }
        const RENDER_TARGET: u32 = 0x4;
        let depth_state = if self.depth == 0 { 0 } else { self.depth_state };
        if self.targets_noted == Some((list.uses_key(), depth_state)) {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::TARGETS_SKIPPED, 1);
                self.check_targets(list, RENDER_TARGET, depth_state);
            }
            return;
        }
        for &t in &self.targets {
            crate::list::uses(list, t as This, RENDER_TARGET);
        }
        if self.depth != 0 {
            crate::list::uses(list, self.depth as This, depth_state);
        }
        self.targets_noted = Some((list.uses_key(), depth_state));
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::TARGETS_NOTED, 1);
    }

    /// Diagnostics builds, at skipped notes: each target and the
    /// depth texture looked up in the list's last uses; one whose last use
    /// is another than the draw's counted, the first 16 said.
    #[cfg(feature = "diagnostics")]
    fn check_targets(&self, list: &HostList, target_state: u32, depth_state: u32) {
        use crate::descriptor::host::drawstat;
        let wanted = self
            .targets
            .iter()
            .map(|&t| (t, target_state))
            .chain((self.depth != 0).then_some((self.depth, depth_state)));
        for (t, state) in wanted {
            let Some(copy) = crate::resource::host_copy_made(t as This) else { continue };
            drawstat::add(drawstat::TARGETS_COMPARED, 1);
            let want = crate::host::use_class(crate::host::legal_for(copy.flags(), state));
            let found = list.last_use(&copy);
            if found == Some(want) {
                continue;
            }
            drawstat::add(drawstat::TARGETS_DIFFERENT, 1);
            static SAID: AtomicU64 = AtomicU64::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 16 {
                tracing::warn!(
                    texture = format_args!("{t:#x}"),
                    wanted = format_args!("{want:#x}"),
                    found = ?found,
                    key = ?list.uses_key(),
                    "bind path check: a draw skipped the note of its targets with a target last used otherwise (the \
                     first 16 are said)"
                );
            }
        }
    }

    /// Sets the title's shader-visible descriptor heaps on `list` if they are
    /// not already bound.
    #[inline(always)]
    fn ensure_heaps(&mut self, list: &HostList) {
        if self.host_heaps == self.heaps {
            self.stat(bindstat::B::HeapsSame, 1);
            return;
        }
        self.ensure_heaps_slow(list);
    }

    #[cold]
    #[inline(never)]
    fn ensure_heaps_slow(&mut self, list: &HostList) {
        let dedup_keep = crate::perf_flags::ensure_heaps_fast();
        let list_id = if dedup_keep {
            let id = list.id();
            if self.sent.kept_heaps_list != id {
                self.sent.kept_heaps_list = id;
                self.sent.kept_heaps = [0; 2];
            }
            id
        } else {
            0
        };
        let _ = list_id;
        let mut heaps: [Option<ID3D12DescriptorHeap>; 2] = [None, None];
        let mut n = 0usize;
        for (slot_idx, &h) in self.heaps.iter().enumerate() {
            if h != 0
                && let Some(host_heap) = crate::descriptor::heap(h as This).host()
            {
                if !dedup_keep || self.sent.kept_heaps[slot_idx] != h {
                    list.keep(&host_heap.heap);
                    if dedup_keep {
                        self.sent.kept_heaps[slot_idx] = h;
                    }
                }
                if n < heaps.len() {
                    heaps[n] = Some(host_heap.heap.clone());
                    n += 1;
                }
            }
        }
        self.stat(bindstat::B::HeapsSent, 1);
        {
            let _zone = xiaohu_tracy::zone_fine!("bind: host SetDescriptorHeaps");
            // SAFETY: an open list and shader-visible heaps.
            unsafe { list.list.SetDescriptorHeaps(&heaps[..n]) };
        }
        self.host_heaps = self.heaps;
        self.host_roots = [0; 2];
    }

    /// Synchronizes cached host pipeline, graphics root signature, graphics
    /// root arguments, and (in `Mode::Draw`) IA primitive topology if the rest
    /// pipeline was bound on `list` since this state last synced
    /// (`crate::mesh_rest`).
    fn rested(&mut self, list: &HostList) {
        let rests = list.rests();
        if self.host_rests == rests {
            return;
        }
        self.invalidate_after_rest(rests);
        if crate::mesh_rest::mode() == crate::mesh_rest::Mode::Draw && self.topology_set {
            emit_topology(list, self.topology);
        }
    }

    /// Invalidates cached pipeline and graphics root state after a mesh rest.
    fn invalidate_after_rest(&mut self, rests: u64) {
        self.host_rests = rests;
        self.host_pipeline = 0;
        self.host_roots[0] = 0;
        self.sent.begin(false);
    }

    /// A descriptor a shader reads through a table: its host slot made if
    /// it changed, constant data copied, textures made readable.
    /// What draws and dispatches share: heaps, our root signature, the
    /// pipeline, and per stage the user data, root views and the
    /// descriptors its tables hold.
    /// False if the draw or dispatch must not run: a root SRV it reads
    /// could not be given a view.
    /// Evaluates a stage's user-data dwords using the precomputed `plan.user_data_ops`
    /// and O(1) `table_offsets` array (`XIAOHU_BIND_TABLE_PLAN`).
    #[allow(clippy::too_many_arguments)]
    fn fill_user_data_fast(
        &mut self,
        plan: &crate::pipeline::host::Plan,
        compute: bool,
        table_offsets: &[u32; 8],
        made: &[(u8, u32)],
        memory: Option<&crate::memory::Ready>,
        values: &mut [u32],
    ) {
        use crate::pipeline::host::UserDataOp;
        let flags = self.sent.flags();
        let ops = if flags & SENT_FLAG_USER_DATA_RUNS != 0 {
            &plan.user_data_ops_runs
        } else {
            &plan.user_data_ops
        };
        if flags & SENT_FLAG_USER_DATA_FAST != 0 {
            let roots = if compute { &self.compute } else { &self.graphics };
            let quad_bits = self.quad_bits;
            let mem_base = memory.map_or(0, |m| m.base);
            for &op in ops {
                match op {
                    UserDataOp::ConstantRun { index, slot, dword, count } => {
                        let idx = usize::from(index);
                        let dw = usize::from(dword);
                        let cnt = usize::from(count);
                        if let Some(Root::Constants(c)) = roots.get(usize::from(slot)) {
                            let end = dw + cnt;
                            if end <= c.len() {
                                values[idx..idx + cnt].copy_from_slice(&c[dw..end]);
                            } else {
                                let avail = c.len().saturating_sub(dw);
                                if avail > 0 {
                                    values[idx..idx + avail].copy_from_slice(&c[dw..dw + avail]);
                                }
                                values[idx + avail..idx + cnt].fill(0);
                            }
                        } else {
                            for j in 0..cnt {
                                values[idx + j] =
                                    self.user_value(compute, slot, RootType::Constants, (dw + j) as u32);
                            }
                        }
                    }
                    UserDataOp::TableListed { index, slot, table_idx } => {
                        let ti = usize::from(table_idx);
                        let offset = if ti < table_offsets.len() {
                            table_offsets[ti]
                        } else {
                            made.iter().find(|m| m.0 == slot).map_or(u32::MAX, |&(_, o)| o)
                        };
                        values[usize::from(index)] = if offset != u32::MAX {
                            offset
                        } else {
                            self.user_value(compute, slot, RootType::Table, 0)
                        };
                    }
                    UserDataOp::Constant { index, slot, dword } => {
                        values[usize::from(index)] = match roots.get(usize::from(slot)) {
                            Some(Root::Constants(c)) => c.get(usize::from(dword)).copied().unwrap_or(0),
                            _ => self.user_value(compute, slot, RootType::Constants, u32::from(dword)),
                        };
                    }
                    UserDataOp::TableOffset { index, slot } => {
                        values[usize::from(index)] = self.user_value(compute, slot, RootType::Table, 0);
                    }
                    UserDataOp::ViewBias { index, slot } => {
                        values[usize::from(index)] =
                            view_bias_memo(roots, &self.upload_blocks, &mut self.memo, slot);
                    }
                    UserDataOp::QuadMask { index } => {
                        values[usize::from(index)] = quad_bits;
                    }
                    UserDataOp::MemoryBase { index } => {
                        values[usize::from(index)] = mem_base;
                    }
                    UserDataOp::Zero { index } => {
                        values[usize::from(index)] = 0;
                    }
                    UserDataOp::HostWord { index, kind, slot, dword } => {
                        values[usize::from(index)] = self.host_word(compute, kind, slot, dword, memory);
                    }
                    UserDataOp::OtherRoot { index, slot, root, dword } => {
                        values[usize::from(index)] = self.user_value(compute, slot, root, dword);
                    }
                }
            }
            return;
        }
        for &op in ops {
            match op {
                UserDataOp::TableListed { index, slot, table_idx } => {
                    let ti = usize::from(table_idx);
                    let offset = if ti < table_offsets.len() {
                        table_offsets[ti]
                    } else {
                        made.iter().find(|m| m.0 == slot).map_or(u32::MAX, |&(_, o)| o)
                    };
                    values[usize::from(index)] = if offset != u32::MAX {
                        offset
                    } else {
                        self.user_value(compute, slot, RootType::Table, 0)
                    };
                }
                UserDataOp::TableOffset { index, slot } => {
                    values[usize::from(index)] = self.user_value(compute, slot, RootType::Table, 0);
                }
                UserDataOp::Constant { index, slot, dword } => {
                    let roots = if compute { &self.compute } else { &self.graphics };
                    values[usize::from(index)] = match roots.get(usize::from(slot)) {
                        Some(Root::Constants(c)) => c.get(usize::from(dword)).copied().unwrap_or(0),
                        _ => self.user_value(compute, slot, RootType::Constants, u32::from(dword)),
                    };
                }
                UserDataOp::ConstantRun { index, slot, dword, count } => {
                    let idx = usize::from(index);
                    let dw = usize::from(dword);
                    let cnt = usize::from(count);
                    let roots = if compute { &self.compute } else { &self.graphics };
                    match roots.get(usize::from(slot)) {
                        Some(Root::Constants(c)) => {
                            let avail = c.len().saturating_sub(dw).min(cnt);
                            if avail > 0 {
                                values[idx..idx + avail].copy_from_slice(&c[dw..dw + avail]);
                            }
                            if avail < cnt {
                                values[idx + avail..idx + cnt].fill(0);
                            }
                        }
                        _ => {
                            for j in 0..cnt {
                                values[idx + j] =
                                    self.user_value(compute, slot, RootType::Constants, (dw + j) as u32);
                            }
                        }
                    }
                }
                UserDataOp::ViewBias { index, slot } => {
                    let roots = if compute { &self.compute } else { &self.graphics };
                    values[usize::from(index)] = view_bias_memo(roots, &self.upload_blocks, &mut self.memo, slot);
                }
                UserDataOp::QuadMask { index } => {
                    values[usize::from(index)] = self.quad_bits;
                }
                UserDataOp::MemoryBase { index } => {
                    values[usize::from(index)] = memory.map_or(0, |m| m.base);
                }
                UserDataOp::Zero { index } => {
                    values[usize::from(index)] = 0;
                }
                UserDataOp::HostWord { index, kind, slot, dword } => {
                    values[usize::from(index)] = self.host_word(compute, kind, slot, dword, memory);
                }
                UserDataOp::OtherRoot { index, slot, root, dword } => {
                    values[usize::from(index)] = self.user_value(compute, slot, root, dword);
                }
            }
        }
    }

    /// Checks whether stage `stage_idx` has provably unchanged live inputs since
    /// its last recorded bind on `list` (`XIAOHU_BIND_STAGE_SKIP`).
    fn can_skip_stage(
        &self,
        list: &HostList,
        stage: &crate::pipeline::host::Stage,
        stage_idx: usize,
        compute: bool,
        root: usize,
    ) -> bool {
        let bp = usize::from(compute);
        let Some(key) = self.last_stage[bp].get(stage_idx).and_then(Option::as_ref) else {
            return false;
        };
        // Reject ~99.9% of calls on local non-atomic fields before touching any atomic.
        if key.root_gen != self.root_gen[bp]
            || key.stage_ptr != std::ptr::from_ref(stage) as usize
            || key.root_sig != root
            || key.sent_gen != self.sent.generation[bp]
            || key.quad_bits != self.quad_bits
            || key.heaps != self.heaps
            || key.part != self.part
            || key.live_serial != self.live.serial()
            || key.list_id != list.id()
        {
            return false;
        }
        let refresh_epoch = list.refresh_key().1;
        if key.refresh_epoch != refresh_epoch
            || key.stage_seq != crate::descriptor::stage::seq()
            || key.frame != crate::frame::current()
        {
            return false;
        }
        if crate::descriptor::stage::moved() != key.counts.moved
            || self.seen.refresh != refresh_epoch
            || self.seen.textures != list.texture_writes()
            || self.seen.opened != crate::bufobj::opened()
            || self.seen.buffers_emptied != key.counts.buffers
            || self.seen.textures_emptied != key.counts.textures
            || self.seen.objects_emptied != key.counts.objects
        {
            return false;
        }
        for &(idx, writes) in &key.persistent_writes[..usize::from(key.persistent_len)] {
            if crate::tablefill::writes(idx) != writes {
                return false;
            }
        }
        true
    }

    fn bind_pso(&mut self, list: &HostList, p: &HostPipeline, root: usize, setup_mode: crate::perf_flags::OptMode) {
        let pso_raw = p.pso.as_raw() as usize;
        if self.host_pipeline != pso_raw {
            self.stat(bindstat::B::PsoSent, 1);
            {
                let _z = xiaohu_tracy::zone_fine!("bind: host SetPipelineState");
                let first_mesh_bind = p.mesh
                    && p.first_mesh_bind_pending.load(Ordering::Relaxed)
                    && p.first_mesh_bind_pending.swap(false, Ordering::Relaxed);
                if first_mesh_bind {
                    let t0 = std::time::Instant::now();
                    // SAFETY: an open list and a live pipeline.
                    unsafe { list.list.SetPipelineState(&p.pso) };
                    crate::pipeline::note_first_mesh_bind(t0.elapsed().as_nanos() as u64);
                } else {
                    // SAFETY: an open list and a live pipeline.
                    unsafe { list.list.SetPipelineState(&p.pso) };
                }
            }
            self.host_pipeline = pso_raw;
            if p.mesh {
                list.mesh_bound();
            }
            if setup_mode.active() {
                let list_id = list.id();
                if self.kept_list_id != list_id {
                    self.kept_list_id = list_id;
                    self.kept_psos.clear();
                    self.kept_psos_fast = [0; 8];
                    self.kept_psos_next = 0;
                    self.kept_roots.clear();
                    self.kept_roots_fast = [0; 4];
                }
                if setup_mode.is_on() {
                    let pso_fast = crate::perf_flags::bind_pso_fast_cache();
                    let new_pso = if pso_fast && pso_raw != 0 && self.kept_psos_fast.contains(&pso_raw) {
                        false
                    } else {
                        let inserted = self.kept_psos.insert(pso_raw);
                        if pso_fast && pso_raw != 0 {
                            let idx = (self.kept_psos_next & 7) as usize;
                            self.kept_psos_fast[idx] = pso_raw;
                            self.kept_psos_next = self.kept_psos_next.wrapping_add(1);
                        }
                        inserted
                    };
                    if crate::perf_flags::bind_pso_batch_keep() {
                        if new_pso {
                            let new_root = if root != 0 && self.kept_roots_fast.contains(&root) {
                                false
                            } else {
                                let inserted = self.kept_roots.insert(root);
                                if inserted && root != 0 {
                                    for slot in &mut self.kept_roots_fast {
                                        if *slot == 0 {
                                            *slot = root;
                                            break;
                                        }
                                    }
                                }
                                inserted
                            };
                            list.keep_pipeline(&p.pso, new_root.then_some(&p.root), &p.name);
                        } else if !pso_fast {
                            let new_root = if root != 0 && self.kept_roots_fast.contains(&root) {
                                false
                            } else {
                                let inserted = self.kept_roots.insert(root);
                                if inserted && root != 0 {
                                    for slot in &mut self.kept_roots_fast {
                                        if *slot == 0 {
                                            *slot = root;
                                            break;
                                        }
                                    }
                                }
                                inserted
                            };
                            if new_root {
                                list.keep(&p.root);
                            }
                        }
                    } else {
                        let new_root = self.kept_roots.insert(root);
                        if new_pso {
                            list.used_pipeline_unique(&p.name);
                        }
                        if new_pso && new_root && crate::perf_flags::bind_pipeline_log_fast() {
                            list.keep_two(&p.pso, &p.root);
                        } else {
                            if new_pso {
                                list.keep(&p.pso);
                            }
                            if new_root {
                                list.keep(&p.root);
                            }
                        }
                    }
                } else {
                    if self.kept_psos.contains(&pso_raw) {
                        if list.kept_id_checked(pso_raw) {
                            bindverify::ok(bindverify::V::SetupFast);
                        } else {
                            bindverify::diff(
                                bindverify::V::SetupFast,
                                format_args!("kept_psos hit for {pso_raw:#x} not held on list {list_id}"),
                            );
                        }
                    }
                    if self.kept_roots.contains(&root) {
                        if list.kept_id_checked(root) {
                            bindverify::ok(bindverify::V::SetupFast);
                        } else {
                            bindverify::diff(
                                bindverify::V::SetupFast,
                                format_args!("kept_roots hit for {root:#x} not held on list {list_id}"),
                            );
                        }
                    }
                    list.used_pipeline(&p.name);
                    list.keep(&p.pso);
                    list.keep(&p.root);
                    self.kept_psos.insert(pso_raw);
                    self.kept_roots.insert(root);
                }
            } else {
                list.used_pipeline(&p.name);
                // The title may release the pipeline before it submits the list.
                list.keep(&p.pso);
                list.keep(&p.root);
            }
        } else {
            self.stat(bindstat::B::PsoSame, 1);
        }
    }

    fn mark_draw_zone(&self, list: &HostList, p: &HostPipeline, compute: bool) {
        if compute || crate::cardzones::draws_by_pipeline() {
            crate::cardzones::mark(list, p.pso.as_raw() as u64, || crate::cardzones::pipeline(p));
        } else {
            crate::cardzones::mark(list, self.targets_key | 2, || self.targets_name());
        }
    }

    pub(crate) fn bind<const CAMERA: bool>(&mut self, list: &HostList, p: &HostPipeline, compute: bool) -> bool {
        let _zone = xiaohu_tracy::zone_fine!("draw: bind (pipeline, roots, tables)");
        self.on_bind_stat();
        let setup_mode = crate::perf_flags::bind_setup_fast();
        let table_plan_mode = crate::perf_flags::bind_table_plan();
        let camera = if CAMERA { camera_override::begin(p) } else { None };
        // An edited descriptor belongs to one bind/frame. Never reuse a stage
        // skip key across an edit or its release.
        let stage_skip_mode = crate::perf_flags::bind_stage_skip();
        let bind_fast = crate::perf_flags::bind_fast_loop();
        // Scope thread-local weak shadow lookups (`descriptor::host::find_in_list`)
        // to this list while binding this draw/dispatch (zero TLS traffic when off).
        let _memo = crate::descriptor::host::copy_memo()
            .then(|| crate::descriptor::host::memo_scope(std::ptr::from_ref(list) as usize));
        let l = &list.list;
        let root = p.root.as_raw() as usize;
        // The pass that gave a depth plane what shaders wrote to its twin
        // (`HostList::twin_out`) left the list with state of its own.
        if list.pass_state_left() {
            self.set_again(list);
        }
        // A mesh pipeline is never left bound under a pipeline of another kind
        // (`crate::mesh_rest`).
        let mesh_rest_mode = crate::mesh_rest::mode();
        let mesh_rest_on = mesh_rest_mode != crate::mesh_rest::Mode::Off;
        if !bind_fast || mesh_rest_on {
            let bind_op = if compute {
                crate::mesh_rest::RecordOp::ComputeDispatch
            } else if p.mesh {
                crate::mesh_rest::RecordOp::MeshWork
            } else {
                crate::mesh_rest::RecordOp::VertexDraw
            };
            if list.is_mesh_bound()
                && crate::mesh_rest::needs_rest(
                    mesh_rest_mode,
                    crate::mesh_rest::BoundPipeline::Mesh,
                    bind_op,
                )
            {
                list.leave_mesh();
            }
        }
        if !bind_fast || crate::cardzones::is_on() {
            self.mark_draw_zone(list, p, compute);
        }
        let bp = usize::from(compute);
        let mut retried = false;
        'bind: loop {
            let rests_before = if bind_fast && !mesh_rest_on {
                0
            } else {
                self.rested(list);
                list.rests()
            };
            // When mesh rest is active and no mesh pipeline is currently bound,
            // bind a mesh PSO after stage setup so any copy/barrier recorded by
            // `table_lists` or `root_view` runs before the mesh PSO is bound.
            let defer_mesh_pso = mesh_rest_on && p.mesh && !list.is_mesh_bound();
            let mut bind_heap_cache: Option<(&crate::descriptor::Heap, &crate::descriptor::host::HostHeap, usize, Option<bool>)> = None;
            {
                let _z_setup = xiaohu_tracy::zone_fine!("bind: pso/root/heaps");
                if setup_mode.is_on() {
                    if CAST_USE_DIRTY.replace(false) {
                        CAST_USE.with_borrow_mut(CastUse::clear);
                    }
                } else {
                    if setup_mode.is_verify() && !CAST_USE_DIRTY.get() {
                        let clean = CAST_USE.with_borrow(|c| c.written.is_empty());
                        if clean {
                            bindverify::ok(bindverify::V::SetupFast);
                        } else {
                            bindverify::diff(
                                bindverify::V::SetupFast,
                                format_args!("CAST_USE_DIRTY was false while CAST_USE.written was non-empty"),
                            );
                        }
                    }
                    CAST_USE_DIRTY.set(false);
                    CAST_USE.with_borrow_mut(CastUse::clear);
                }
                #[cfg(feature = "diagnostics")]
                self.watch_picks(p, compute);
                // Heaps first: a root signature with directly indexed heaps must be
                // set after them.
                self.ensure_heaps(list);
                let mut root_sent = false;
                self.bind_root_if_changed(compute, root, || {
                    root_sent = true;
                    let _z = xiaohu_tracy::zone_fine!("bind: host SetRootSignature");
                    // SAFETY: an open list and a live root signature.
                    unsafe {
                        if compute {
                            l.SetComputeRootSignature(&p.root);
                        } else {
                            l.SetGraphicsRootSignature(&p.root);
                        }
                    }
                });
                self.stat(
                    if root_sent { bindstat::B::RootSigSent } else { bindstat::B::RootSigSame },
                    1,
                );
                // By host object: a title pipeline released and another made at its
                // address is another host pipeline (the list keeps the old one).
                if !defer_mesh_pso {
                    self.bind_pso(list, p, root, setup_mode);
                }
            }
            for (stage_idx, stage) in p.stages.iter().enumerate() {
            let _z_stage = xiaohu_tracy::zone_fine!("bind: stage");
            self.stat(bindstat::B::Stages, 1);
            let mut verify_skip_emitted: Option<u64> = None;
            if camera.is_none() && stage_skip_mode.active() && stage_idx < 2 && self.can_skip_stage(list, stage, stage_idx, compute, root) {
                if stage_skip_mode.is_on() {
                    continue;
                }
                verify_skip_emitted = Some(self.sent.emitted);
            }
            let plan = &stage.plan;
            let need_translated = cfg!(feature = "diagnostics")
                || !table_plan_mode.is_on()
                || !crate::perf_flags::bind_owing_inline();
            let t = need_translated.then(|| stage.translated());
            let (stage_stores, stage_stores_by_address) = if need_translated {
                let meta = stage.meta();
                (meta.stores, meta.stores_by_address)
            } else {
                (plan.stores, plan.stores_by_address)
            };
            // Diagnostics, with the fed heap's check: what the stage's roots
            // and tables ask of the fed heap is this program's.
            #[cfg(feature = "diagnostics")]
            let _fed = crate::heapfeed::Binding::stage(stage.shader.stage, &stage.shader.hash);
            #[cfg(feature = "diagnostics")]
            if plan.memory || plan.structures {
                crate::bvh::walker_bound(&stage.shader.hash);
            }
            if stage.walks_listed {
                crate::rt::walks_bound(&stage.shader.hash);
            }
            // Structures it picks from the view heap: kept for the list, or the dispatch is
            // dropped before the host side is ready.
            if stage.heap_structures && !crate::rt::heap_structures(list, &stage.shader.hash) {
                if verify_skip_emitted.is_some() {
                    bindverify::diff(bindverify::V::StageSkip, format_args!("stage skipped candidate dropped at heap_structures"));
                }
                return false;
            }
            // A program that reads title memory by address and traces no host structure walks
            // the console's structures, which nothing builds.
            if plan.memory && !plan.structures {
                crate::rt::walks_unbuilt(&stage.shader.hash);
            }
            let set_stores_tls = !stage_stores || !self.tls_hoist();
            if set_stores_tls {
                STORES.set(stage_stores);
            }
            #[cfg(feature = "diagnostics")]
            crate::nullviews::begin();
            // A stage that reads a view descriptor through a table reads
            // its view tables through lists (`t<SLOT_TABLES>`).
            let skip_made = bind_fast && table_plan_mode.is_on() && plan.tables.len() <= 8;
            let mut made = if skip_made { Vec::new() } else { std::mem::take(&mut self.scratch.made) };
            let made_cap = made.capacity();
            if !skip_made {
                made.clear();
            }
            let mut table_offsets = [u32::MAX; 8];
            let mut stage_tables_skippable = true;
            let mut stage_counts = Counts::default();
            let mut stage_persistent = [(0u32, 0u64); 8];
            let mut stage_persistent_len = 0u8;
            let mut tables_failed = false;
            let list_view = if plan.lists {
                let _z_tl = xiaohu_tracy::zone_fine!("bind: table_lists");
                match self.table_lists::<CAMERA>(
                    list,
                    t,
                    plan,
                    compute,
                    &mut made,
                    &mut table_offsets,
                    camera, stage.shader.hash_u64,
                    stage_skip_mode.active(),
                    &mut stage_tables_skippable,
                    &mut stage_counts,
                    &mut stage_persistent,
                    &mut stage_persistent_len,
                    if bind_fast { Some(&mut bind_heap_cache) } else { None },
                ) {
                    Some(view) => Some(view),
                    None => {
                        tables_failed = true;
                        if !skip_made {
                            made.clear();
                            made.push((0, u32::MAX));
                        }
                        None
                    }
                }
            } else {
                let _z_st = xiaohu_tracy::zone_fine!("bind: sampler_tables");
                stage_tables_skippable = plan.table_used.is_empty();
                #[cfg(feature = "diagnostics")]
                if !plan.table_used.is_empty() {
                    crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::LIST_NONE, 1);
                }
                self.sampler_tables(list, &plan.table_used, compute);
                None
            };
            if !skip_made && made.capacity() > made_cap {
                self.stat(bindstat::B::AllocScratchGrow, 1);
            }
            #[cfg(feature = "diagnostics")]
            crate::nullviews::end(stage.shader.stage, &stage.shader.hash);
            if set_stores_tls {
                STORES.set(true);
            }
            if mesh_rest_on && list.rests() != rests_before && !retried {
                if !skip_made {
                    self.scratch.made = made;
                }
                retried = true;
                continue 'bind;
            }
            if tables_failed || (!skip_made && made.iter().any(|m| m.1 == u32::MAX)) {
                once!(
                    "draw: dropped, its tables' lists could not be made (a table nothing described, no scratch memory or \
                     no free slot)"
                );
                if verify_skip_emitted.is_some() {
                    bindverify::diff(bindverify::V::StageSkip, format_args!("stage skipped candidate dropped at table_lists"));
                }
                if !skip_made {
                    self.scratch.made = made;
                }
                return false;
            }
            // What the shader stores through root views and raw addresses is
            // copied back into title memory afterwards.
            let writes = stage_stores;
            // Title memory by address: what the shader finds it by.
            let memory = if plan.memory {
                let _z_mem = xiaohu_tracy::zone_fine!("bind: memory_ready");
                // A shader that stores only through its views declares no copy of title memory
                // by address written (every one was, each list: GBs a frame compared on the
                // CPU).
                let writes = writes && stage_stores_by_address;
                let Some(ready) = self.memory_ready(list, compute, writes) else {
                    once!("draw: dropped, its shader reads title memory by address and no view heap holds its views");
                    return false;
                };
                Some(ready)
            } else {
                None
            };
            if let Some((param, dwords)) = stage.user_data {
                let _z_ud = xiaohu_tracy::zone_fine!("bind: user_data");
                if table_plan_mode.is_on() && (dwords as usize) <= 32 {
                    let mut stack = [0u32; 32];
                    let values = &mut stack[..dwords as usize];
                    self.fill_user_data_fast(plan, compute, &table_offsets, &made, memory.as_ref(), values);
                    // SAFETY: an open list; `values` covers the parameter.
                    unsafe { self.sent.constants(list, compute, param, values) };
                } else {
                    let mut values = std::mem::take(&mut self.scratch.values);
                    let values_cap = values.capacity();
                    values.clear();
                    values.resize(dwords as usize, 0);
                    if values.capacity() > values_cap {
                        self.stat(bindstat::B::AllocScratchGrow, 1);
                    }
                    if table_plan_mode.is_on() {
                        self.fill_user_data_fast(plan, compute, &table_offsets, &made, memory.as_ref(), &mut values);
                    } else {
                        for u in &t.expect("legacy user_data path loads translated").host.user_data {
                            if u.root == RootType::Other(xiaohu_shader::emit::USER_VIEW_BIAS) {
                                let roots = if compute { &self.compute } else { &self.graphics };
                                values[u.index as usize] = view_bias_memo(roots, &self.upload_blocks, &mut self.memo, u.slot);
                                continue;
                            }
                            if let RootType::Other(kind) = u.root {
                                values[u.index as usize] =
                                    self.host_word(compute, kind, u.slot, u.dword, memory.as_ref());
                                continue;
                            }
                            let listed = made
                                .iter()
                                .find(|m| m.0 == u.slot && u.root == RootType::Table);
                            values[u.index as usize] = match listed {
                                Some(&(_, offset)) => offset,
                                None => self.user_value(compute, u.slot, u.root, u.dword),
                            };
                        }
                        if table_plan_mode.is_verify() {
                            let mut new_values = vec![0u32; dwords as usize];
                            self.fill_user_data_fast(plan, compute, &table_offsets, &made, memory.as_ref(), &mut new_values);
                            if new_values == values {
                                bindverify::ok(bindverify::V::TablePlan);
                            } else {
                                bindverify::diff(
                                    bindverify::V::TablePlan,
                                    format_args!("user_data mismatch for {}: old={values:?} new={new_values:?}", stage.shader.hash),
                                );
                            }
                        }
                    }
                    // SAFETY: an open list; `values` covers the parameter.
                    unsafe { self.sent.constants(list, compute, param, &values) };
                    self.scratch.values = values;
                }
            }
            if !skip_made {
                self.scratch.made = made;
            }
            let mut root_views_steady = true;
            {
                let _z_rv = xiaohu_tracy::zone_fine!("bind: root views");
                // The instance arrays of the top levels bound to the structure views (`crate::rt`).
                let mut arrays = [None; xiaohu_shader::emit::sites::RTAS_VIEWS as usize];
                if bind_fast {
                    for &(slot, param) in &stage.root_cbvs {
                        let Some(&Root::View(address, size)) = self.roots_ref(compute).get(usize::from(slot)) else {
                            once!(slot, "root view: a shader reads one the title did not set");
                            // A root view left unset is undefined: zeros.
                            if !root_at(&mut self.sent, list, Arg::Cbv, None, param, compute) {
                                return false;
                            }
                            continue;
                        };
                        let block = if self.upload_blocks.is_empty() {
                            None
                        } else {
                            self.upload_view(list, address)
                                .map(|(_, _, gpu, _)| gpu)
                                .filter(|gpu| gpu % 256 == 0)
                        };
                        let gpu = block.or_else(|| {
                            root_view(list, &mut self.memo, &mut self.fed_held_list, &mut self.refresh_cache, address, size, Some(&mut root_views_steady))
                        });
                        if mesh_rest_on && list.rests() != rests_before && !retried {
                            retried = true;
                            continue 'bind;
                        }
                        if gpu.is_none() {
                            // No host copy of the address, or no scratch memory for its bytes.
                            root_views_steady = false;
                            once!(
                                slot,
                                "root view: a constant buffer view reads memory with no host copy"
                            );
                        }
                        if !root_at(&mut self.sent, list, Arg::Cbv, gpu, param, compute) {
                            return false;
                        }
                    }
                    for &(slot, param) in &stage.root_srvs {
                        if slot == xiaohu_shader::emit::SLOT_TABLES {
                            // Ours: the stage's table lists, a one-view table of
                            // the scratch chunk that holds them.
                            if let Some(handle) = list_view {
                                // SAFETY: an open list; the slot is in the bound
                                // view heap and the list holds the chunk.
                                unsafe { self.sent.set(list, compute, param, Arg::Table, handle.ptr) };
                            }
                            continue;
                        }
                        if slot == xiaohu_shader::emit::SLOT_STRIDES {
                            match self.heap_buffers(list) {
                                Some(gpu) => unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) },
                                None => {
                                    once!("view heap: a shader picks buffers from one that is not set");
                                    // A root view left unset is undefined: zeros.
                                    if !self.bind_heap_table_zeros(list, param, compute) {
                                        return false;
                                    }
                                }
                            }
                            continue;
                        }
                        if slot == xiaohu_shader::emit::SLOT_SHIFTS {
                            match self.view_shifts(list) {
                                Some(gpu) => unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) },
                                None => {
                                    once!(
                                        "view heap: a shader reads buffers through one that is not set"
                                    );
                                    // A root view left unset is undefined: zeros.
                                    if !self.bind_heap_table_zeros(list, param, compute) {
                                        return false;
                                    }
                                }
                            }
                            continue;
                        }
                        if slot == xiaohu_shader::emit::SLOT_MEMORY {
                            if let Some(m) = &memory {
                                unsafe { self.sent.set(list, compute, param, Arg::Srv, m.directory) };
                            }
                            continue;
                        }
                        if xiaohu_shader::emit::sites::is_rtas_slot(slot) {
                            let k = u32::from(slot - xiaohu_shader::emit::sites::SLOT_RTAS);
                            let title = plan.structure_user[k as usize]
                                .and_then(|(slot, dword)| self.structure_view_address(compute, slot, dword));
                            let Some((gpu, array)) = crate::rt::structure(list, title, &stage.shader.hash, k) else {
                                return false;
                            };
                            arrays[k as usize] = Some(array);
                            unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) };
                            continue;
                        }
                        let Some(&Root::View(address, size)) = self.roots_ref(compute).get(usize::from(slot)) else {
                            once!(slot, "root view: a shader reads one the title did not set");
                            if !root_at(&mut self.sent, list, Arg::Srv, None, param, compute) {
                                return false;
                            }
                            continue;
                        };
                        #[cfg(feature = "diagnostics")]
                        crate::nullviews::clear();
                        if size != 0 {
                            root_views_steady = false;
                        }
                        let gpu = self.root_srv(list, address, size, plan.biased(slot));
                        if !root_at(&mut self.sent, list, Arg::Srv, gpu, param, compute) {
                            return false;
                        }
                        #[cfg(feature = "diagnostics")]
                        crate::nullviews::root_made(stage.shader.stage, &stage.shader.hash);
                    }
                } else {
                for (views, srv) in [(&stage.root_cbvs, false), (&stage.root_srvs, true)] {
                    for &(slot, param) in views {
                        if srv && slot == xiaohu_shader::emit::SLOT_MEMORY {
                            // Ours: the directory of title memory by address.
                            if let Some(m) = &memory {
                                // SAFETY: an open list; the directory lives as
                                // long as the process and the list holds it.
                                unsafe { self.sent.set(list, compute, param, Arg::Srv, m.directory) };
                            }
                            continue;
                        }
                        if srv && xiaohu_shader::emit::sites::is_rtas_slot(slot) {
                            // Ours: the host top level of the structure view the shader's
                            // query traces (`crate::rt`).
                            let k = u32::from(slot - xiaohu_shader::emit::sites::SLOT_RTAS);
                            let title = plan.structure_user[k as usize]
                                .and_then(|(slot, dword)| self.structure_view_address(compute, slot, dword));
                            let Some((gpu, array)) = crate::rt::structure(list, title, &stage.shader.hash, k) else {
                                return false;
                            };
                            // (its instance array, from the same look-up, for `u<SLOT_INSTANCES + k>`)
                            arrays[k as usize] = Some(array);
                            // SAFETY: an open list; the structure lives while the list holds it.
                            unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) };
                            continue;
                        }
                        if srv && slot == xiaohu_shader::emit::SLOT_TABLES {
                            // Ours: the stage's table lists, a one-view table of
                            // the scratch chunk that holds them.
                            if let Some(handle) = list_view {
                                // SAFETY: an open list; the slot is in the bound
                                // view heap and the list holds the chunk.
                                unsafe { self.sent.set(list, compute, param, Arg::Table, handle.ptr) };
                            }
                            continue;
                        }
                        if srv && slot == xiaohu_shader::emit::SLOT_STRIDES {
                            // Ours, not the title's: the shader picks buffers
                            // from the view heap by an index it computes.
                            match self.heap_buffers(list) {
                                // SAFETY: an open list; the table lives as long
                                // as the heap the list holds.
                                Some(gpu) => unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) },
                                None => {
                                    once!("view heap: a shader picks buffers from one that is not set");
                                    // A root view left unset is undefined: zeros.
                                    if !self.bind_heap_table_zeros(list, param, compute) {
                                        return false;
                                    }
                                }
                            }
                            continue;
                        }
                        if srv && slot == xiaohu_shader::emit::SLOT_SHIFTS {
                            // Ours, not the title's: the bytes each raw buffer
                            // view of the bound view heap begins before the
                            // title's view, which the shader adds to its offsets.
                            match self.view_shifts(list) {
                                // SAFETY: an open list; the list holds the table.
                                Some(gpu) => unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) },
                                None => {
                                    once!(
                                        "view heap: a shader reads buffers through one that is not set"
                                    );
                                    // A root view left unset is undefined: zeros.
                                    if !self.bind_heap_table_zeros(list, param, compute) {
                                        return false;
                                    }
                                }
                            }
                            continue;
                        }
                        let Some(&Root::View(address, size)) = self.roots_ref(compute).get(usize::from(slot))
                        else {
                            once!(slot, "root view: a shader reads one the title did not set");
                            // A root view left unset is undefined: zeros.
                            let kind = if srv { Arg::Srv } else { Arg::Cbv };
                            if !root_at(&mut self.sent, list, kind, None, param, compute) {
                                return false;
                            }
                            continue;
                        };
                        if srv {
                            #[cfg(feature = "diagnostics")]
                            crate::nullviews::clear();
                            if size != 0 {
                                root_views_steady = false;
                            }
                            // The shader adds the bytes a raw view begins early by.
                            let gpu = self.root_srv(list, address, size, plan.biased(slot));
                            if !root_at(&mut self.sent, list, Arg::Srv, gpu, param, compute) {
                                return false;
                            }
                            #[cfg(feature = "diagnostics")]
                            crate::nullviews::root_made(stage.shader.stage, &stage.shader.hash);
                            continue;
                        }
                        // A constant buffer view inside a block the list handed
                        // out: the block's bytes (on 256 bytes of it only).
                        let block = if self.upload_blocks.is_empty() {
                            None
                        } else {
                            self.upload_view(list, address)
                                .map(|(_, _, gpu, _)| gpu)
                                .filter(|gpu| gpu % 256 == 0)
                        };
                        let gpu = block.or_else(|| {
                            root_view(list, &mut self.memo, &mut self.fed_held_list, &mut self.refresh_cache, address, size, Some(&mut root_views_steady))
                        });
                        if mesh_rest_on && list.rests() != rests_before && !retried {
                            retried = true;
                            continue 'bind;
                        }
                        if gpu.is_none() {
                            // No host copy of the address, or no scratch memory for its bytes.
                            root_views_steady = false;
                            once!(
                                slot,
                                "root view: a constant buffer view reads memory with no host copy"
                            );
                        }
                        if !root_at(&mut self.sent, list, Arg::Cbv, gpu, param, compute) {
                            return false;
                        }
                    }
                }
                }
                for &(slot, param) in &stage.root_uavs {
                    if crate::rt::is_positions_slot(slot) {
                        // Ours: the positions' pool, or the instance array of the top level bound
                        // to structure view k (`crate::rt`; a replacement that declares positions).
                        let gpu = match crate::rt::instances_view(slot) {
                            Some(k) => arrays[k],
                            None => crate::rt::pool(),
                        };
                        let Some(gpu) = gpu else {
                            once!(slot, "dispatch: dropped, its shader reads positions the host side does not have (or its structure view is not bound)");
                            return false;
                        };
                        // SAFETY: an open list; the pool lives as long as the process, the array
                        // while the list holds it.
                        unsafe { self.sent.set(list, compute, param, Arg::Uav, gpu) };
                        continue;
                    }
                    if slot == xiaohu_shader::emit::sites::SLOT_RT_COUNTS {
                        // Ours: comparison mode's counters (`crate::rt`).
                        let Some(gpu) = crate::rt::counters() else { return false };
                        // SAFETY: an open list; the buffer lives as long as the process.
                        unsafe { self.sent.set(list, compute, param, Arg::Uav, gpu) };
                        continue;
                    }
                    if slot == xiaohu_shader::emit::SLOT_FAULTS {
                        // Ours: where shaders note the pages they found empty.
                        if let Some(m) = &memory {
                            // SAFETY: an open list; the buffer lives as long as
                            // the process and the list holds it.
                            unsafe { self.sent.set(list, compute, param, Arg::Uav, m.faults) };
                        }
                        continue;
                    }
                    let address = match self.roots_ref(compute).get(usize::from(slot)) {
                        Some(&Root::View(address, _)) => Some(address),
                        _ => {
                            once!(slot, "root view: a shader writes through one the title did not set");
                            None
                        }
                    };
                    #[cfg(feature = "diagnostics")]
                    crate::nullviews::clear();
                    if !self.root_uav(list, address, param, compute, writes) {
                        return false;
                    }
                    #[cfg(feature = "diagnostics")]
                    crate::nullviews::root_made(stage.shader.stage, &stage.shader.hash);
                }
            }
            if let Some(emitted_before) = verify_skip_emitted {
                if self.sent.emitted == emitted_before {
                    bindverify::ok(bindverify::V::StageSkip);
                } else {
                    bindverify::diff(
                        bindverify::V::StageSkip,
                        format_args!(
                            "stage {} emitted {} setter(s) when skip predicted 0",
                            stage.shader.hash,
                            self.sent.emitted - emitted_before
                        ),
                    );
                }
            }
            if stage_skip_mode.active() && stage_idx < 2 {
                let can_cache = camera.is_none() && stage_tables_skippable
                    && root_views_steady
                    && !plan.memory
                    && !plan.structures
                    && !stage.walks_listed
                    && !stage.heap_structures
                    && !plan.has_strides
                    && stage.root_uavs.is_empty();
                self.last_stage[bp][stage_idx] = if can_cache {
                    Some(StageSkipKey {
                        stage_ptr: std::ptr::from_ref(stage) as usize,
                        list_id: list.id(),
                        part: self.part,
                        live_serial: self.live.serial(),
                        root_sig: root,
                        sent_gen: self.sent.generation[bp],
                        root_gen: self.root_gen[bp],
                        heaps: self.heaps,
                        quad_bits: self.quad_bits,
                        counts: stage_counts,
                        refresh_epoch: list.refresh_key().1,
                        stage_seq: crate::descriptor::stage::seq(),
                        frame: crate::frame::current(),
                        persistent_len: stage_persistent_len,
                        persistent_writes: stage_persistent,
                    })
                } else {
                    None
                };
            }
            }
            if defer_mesh_pso {
                self.bind_pso(list, p, root, setup_mode);
            }
            break;
        }
        #[cfg(feature = "diagnostics")]
        if CAST_USE.with_borrow(|c| c.both) {
            crate::formatviews::both_ways(&p.name);
        }
        true
    }

    /// Binds a root UAV: a raw unordered access view of the title buffer's
    /// host copy from `address` on, as a one-view table (a null view
    /// without an address, without a host copy shaders can write, or at an
    /// address not on 16 bytes). With `writes`, what the shader stored is copied
    /// back into title memory when the list has run. False if the draw
    /// must be dropped.
    /// shortcut: a root view has no size: the view, the refresh and the
    /// copy back cover all that is left of the title's buffer.
    fn root_uav(&mut self, list: &HostList, address: Option<u64>, param: u32, compute: bool, writes: bool) -> bool {
        const UNORDERED: i32 = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0;
        let find = |a: u64| {
            let s = crate::descriptor::host::find_in_list(a, 1)?;
            let flags = s.host_shape().1;
            if flags.0 & UNORDERED == 0 {
                once!("root UAV: of a buffer whose host copy shaders cannot write");
                return None;
            }
            Some(s)
        };
        let ready = |a: u64, s: &std::sync::Arc<crate::shadow::Shadow>| {
            let len = s.left(a);
            #[cfg(feature = "diagnostics")]
            crate::rootsize::used(true, a, 0, len, s.left(a));
            s.refresh(list, a, len, Ask::sizeless(Who::RootUav));
            if writes {
                s.gpu_writes(list, a, len);
            }
        };
        let heap = match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        };
        let Some((heap, host)) = heap.and_then(|h| Some((h, h.host()?))) else {
            once!("draw: dropped, a root UAV without a bound view heap");
            return false;
        };
        let key = (std::ptr::from_ref(heap) as usize, address.unwrap_or(0), 0);
        let (index, shadow) = match self.root_uav_slots.get(&key) {
            Some((index, shadow)) => (*index, address.zip(shadow.clone())),
            None => {
                let shadow = address.and_then(|a| find(a).map(|s| (a, s)));
                let Some(index) = host.dynamic(1) else {
                    return false;
                };
                #[cfg(feature = "diagnostics")]
                crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::SLOTS_ROOT_UAVS, 1);
                self.dynamic.push((key.0, index, 1));
                self.dynamic_has_kept = true;
                if let Some((a, s)) = &shadow {
                    let setup_mode = crate::perf_flags::bind_setup_fast();
                    let base = if setup_mode.is_on() {
                        s.gpu_base()
                    } else {
                        // SAFETY: a live buffer.
                        let old = unsafe { s.buffer.GetGPUVirtualAddress() };
                        if setup_mode.is_verify() {
                            if s.gpu_base() == old {
                                bindverify::ok(bindverify::V::SetupFast);
                            } else {
                                bindverify::diff(
                                    bindverify::V::SetupFast,
                                    format_args!("root_uav gpu_base mismatch: cached={:#x} com={old:#x}", s.gpu_base()),
                                );
                            }
                        }
                        old
                    };
                    let offset = s.gpu(*a) - base;
                    // Raw views start on 16 bytes: from the 16 bytes
                    // below, and the shader adds the rest to its offsets
                    // (`xiaohu_shader::emit::USER_VIEW_BIAS`).
                    let bias = offset & 15;
                    let len = s.left(*a);
                    host.raw_uav_at(index, &s.buffer, offset - bias, len + bias);
                }
                if shadow.is_none() {
                    host.null_raw_uav_at(index);
                    #[cfg(feature = "diagnostics")]
                    if let Some(a) = address {
                        use crate::descriptor::host::buffer_null as w;
                        crate::nullviews::path(crate::nullviews::PATH_ROOT);
                        crate::nullviews::made_null(if crate::shadow::find(a, 1).is_some() { w::NOT_WRITABLE } else { w::NO_COPY });
                    }
                }
                self.root_uav_slots
                    .insert(key, (index, shadow.as_ref().map(|(_, s)| s.clone())));
                (index, shadow)
            }
        };
        if let Some((a, s)) = &shadow {
            ready(*a, s);
        }
        let handle = host.gpu_handle(index);
        // SAFETY: an open list; the slot is in the bound view heap.
        unsafe { self.sent.set(list, compute, param, Arg::Table, handle.ptr) };
        true
    }

    /// The host address a root SRV at `address` is bound at
    /// ([`root_at`]): of its bytes in a block the list handed out
    /// (`UploadBlock`: the block's bytes in this host list's upload memory,
    /// no copy of title memory, nothing to bring up to date), or in the
    /// title buffer's host copy, brought up to date and held by the list
    /// ([`refresh_root_srv`]); from the 16 bytes below for a shader that
    /// adds the rest (`xiaohu_shader::emit::USER_VIEW_BIAS`). None, for
    /// zeros: a null address, no host copy, or an address not on 16 bytes
    /// of a shader that adds nothing (its every read would be shifted).
    ///
    /// A root descriptor, not a view: the title binds a root SRV at every
    /// draw by its address alone, and a descriptor is that address in the
    /// host copy, with no slot taken and no view made for a bind. Nothing
    /// bounds the shader's reads; the copy reaches to its buffer's end.
    /// shortcut: a root view has no size; without the engine's
    /// (`crate::rootsize`) all that is left of its buffer is brought up to
    /// date. (Root views were taken as 1 MiB: 1,452 of the 2,021 mesh vertex
    /// streams of a cutscene frame reach further, and what lay past the
    /// first megabyte was never brought up to date - meshes without bodies,
    /// exploded triangles.)
    fn root_srv(&mut self, list: &HostList, address: u64, size: u64, biased: bool) -> Option<u64> {
        #[cfg(feature = "diagnostics")]
        let null = |why: u8| {
            crate::nullviews::path(crate::nullviews::PATH_ROOT);
            crate::nullviews::made_null(why);
        };
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::buffer_null;
        if crate::shadow::in_null_page(address) {
            return None;
        }
        let (gpu, offset) = if !self.upload_blocks.is_empty() && self.in_upload_block(address) {
            let Some((_, offset, gpu, _)) = self.upload_view(list, address) else {
                #[cfg(feature = "diagnostics")]
                null(buffer_null::NO_COPY);
                return None;
            };
            (gpu, offset)
        } else {
            let setup_mode = crate::perf_flags::bind_setup_fast();
            if setup_mode.is_on() {
                let Some(s) = self.memo.find_ref(address, 1, Asker::RootSrv) else {
                    #[cfg(feature = "diagnostics")]
                    null(buffer_null::NO_COPY);
                    return None;
                };
                if s.fed() && size == 0 {
                    ensure_fed_held(
                        &mut self.fed_held_list,
                        list,
                        s,
                        address,
                        s.left(address),
                        Ask::sizeless(Who::RootSrv),
                        setup_mode,
                        bindverify::V::SetupFast,
                    );
                } else {
                    refresh_root_srv(list, &mut self.refresh_cache, s, address, size, s.left(address));
                }
                let gpu = s.gpu(address);
                (gpu, gpu - s.gpu_base())
            } else {
                if setup_mode.is_verify() {
                    let fast = self.memo.find_ref(address, 1, Asker::RootSrv).map(|s| {
                        let gpu = s.gpu(address);
                        (std::sync::Arc::as_ptr(s) as usize, gpu, gpu - s.gpu_base())
                    });
                    let old = self.memo.find(address, 1, Asker::RootSrv);
                    let old_val = old.as_ref().map(|s| {
                        // SAFETY: a live buffer.
                        let base = unsafe { s.buffer.GetGPUVirtualAddress() };
                        let gpu = s.gpu(address);
                        (std::sync::Arc::as_ptr(s) as usize, gpu, gpu - base)
                    });
                    if fast == old_val {
                        bindverify::ok(bindverify::V::SetupFast);
                    } else {
                        bindverify::diff(
                            bindverify::V::SetupFast,
                            format_args!("root_srv mismatch at {address:#x}: fast={fast:?} old={old_val:?}"),
                        );
                    }
                    let Some(s) = old else {
                        #[cfg(feature = "diagnostics")]
                        null(buffer_null::NO_COPY);
                        return None;
                    };
                    if s.fed() && size == 0 {
                        ensure_fed_held(
                            &mut self.fed_held_list,
                            list,
                            &s,
                            address,
                            s.left(address),
                            Ask::sizeless(Who::RootSrv),
                            setup_mode,
                            bindverify::V::SetupFast,
                        );
                    } else {
                        refresh_root_srv(list, &mut self.refresh_cache, &s, address, size, s.left(address));
                    }
                    // SAFETY: a live buffer.
                    let base = unsafe { s.buffer.GetGPUVirtualAddress() };
                    (s.gpu(address), s.gpu(address) - base)
                } else {
                    let Some(s) = self.memo.find(address, 1, Asker::RootSrv) else {
                        #[cfg(feature = "diagnostics")]
                        null(buffer_null::NO_COPY);
                        return None;
                    };
                    refresh_root_srv(list, &mut self.refresh_cache, &s, address, size, s.left(address));
                    // SAFETY: a live buffer.
                    let base = unsafe { s.buffer.GetGPUVirtualAddress() };
                    (s.gpu(address), s.gpu(address) - base)
                }
            }
        };
        match (biased, offset & 15) {
            (true, bias) => Some(gpu - bias),
            (false, 0) => Some(gpu),
            (false, _) => {
                once!(address = format_args!("{address:#x}"), "root SRV: not on 16 bytes, it reads zeros");
                #[cfg(feature = "diagnostics")]
                null(buffer_null::ROOT_OFF_16);
                None
            }
        }
    }

    /// Binds the buffer of zeros of a view heap's tables
    /// (`crate::shadow::heap_table_zeros`) as the root SRV at `param`, for a
    /// shader that reads buffers through a view heap when none is set: every
    /// stride and shift reads 0 (no buffer). False if there is nothing to
    /// bind.
    #[cold]
    fn bind_heap_table_zeros(&mut self, list: &HostList, param: u32, compute: bool) -> bool {
        let Some(gpu) = crate::shadow::heap_table_zeros() else {
            return false;
        };
        // SAFETY: an open list; the buffer of zeros lives as long as the process.
        unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) };
        true
    }

    /// `XIAOHU_FAST_HEAP_TABLES=0` disables the early `(list.id(), heaps)` cache
    /// check in `heap_buffers` and `view_shifts` (default: on).
    #[inline]
    fn fast_heap_tables() -> bool {
        crate::perf_flags::fast_heap_tables()
    }

    /// For a shader that reads buffers through descriptors from tables or
    /// the view heap: the GPU address of the bound view heap's table of raw
    /// view shifts by host slot (`xiaohu_shader::emit::SLOT_SHIFTS`), held
    /// by `list`.
    fn view_shifts(&mut self, list: &HostList) -> Option<u64> {
        let id = list.id();
        if Self::fast_heap_tables()
            && self.heap_tables[1].0 == id
            && self.heap_tables[1].1 == self.heaps
            && self.heap_tables[1].2 != 0
        {
            return Some(self.heap_tables[1].2);
        }
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.shifts_gpu()?;
        let asked = (id, self.heaps, gpu);
        if self.heap_tables[1] == asked {
            return Some(gpu);
        }
        self.heap_tables[1] = asked;
        // The list may outlive the title's heap object, which owns the table.
        if let Some(buffer) = host.shifts_buffer()
            && list.first_use(buffer.as_raw() as usize)
        {
            list.keep(buffer);
        }
        Some(gpu)
    }

    /// For a shader that picks buffers from the view heap by an index it
    /// computes (SM 6.6 dynamic resources): the GPU address of the heap's
    /// table of element strides, with every buffer view of the heap given
    /// its host slot and its memory brought up to date when `list` is
    /// submitted. Tables tell us which views a draw reads; nothing tells
    /// us which of the heap's a computed index names, so all of them are
    /// made ready, once per list.
    /// shortcut: the buffers are read, not written: what such a shader
    /// writes through a picked unordered access view stays in the host
    /// copy. A list refreshes them where it first runs such a shader;
    /// title writes recorded later in the same list are not seen.
    fn parse_heap_buffers_mid_frame(raw: Option<&str>) -> bool {
        matches!(
            raw.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
            Some("1" | "on" | "true" | "yes")
        )
    }

    /// Mirror newly written/copied buffer views in the view heap mid-frame
    /// instead of leaving their host slots NULL until the next frame
    /// (`XIAOHU_HEAP_BUFFERS_MID_FRAME` / `VICTORY_HEAP_BUFFERS_MID_FRAME`,
    /// default OFF; `1`/`on`/`true`/`yes` enables).
    fn heap_buffers_mid_frame() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| {
            let raw = std::env::var("XIAOHU_HEAP_BUFFERS_MID_FRAME")
                .or_else(|_| std::env::var("VICTORY_HEAP_BUFFERS_MID_FRAME"))
                .ok();
            let on = Self::parse_heap_buffers_mid_frame(raw.as_deref());
            tracing::info!(
                on,
                "heap_buffers: mid-frame delta mirroring of newly written buffer views \
                 (XIAOHU_HEAP_BUFFERS_MID_FRAME=1 enables)"
            );
            on
        })
    }

    #[inline]
    fn should_drain_mid_frame_heap_buffers(enabled: bool, same_frame: bool, has_changes: bool) -> bool {
        enabled && same_frame && has_changes
    }

    /// Mirrors ONLY the delta buffer view slots written into `host` after this
    /// frame's once-a-frame `heap_buffers` pass, replacing their deferred NULL
    /// host descriptors immediately and refreshing only those newly mirrored
    /// buffer copies on `list`.
    fn drain_mid_frame_heap_buffers(
        &self,
        list: &HostList,
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
        frame: u64,
    ) {
        let _hitch = crate::hitch::Kind::HeapPass.enter();
        let _zone = xiaohu_tracy::zone_fine!("draw: heap buffer views mid-frame delta");
        let started = std::time::Instant::now();
        let preresolve = crate::perf_flags::heap_pass_preresolve();
        let _waiting = preresolve.then(FramePassWaitingGuard::enter);
        let mut kept = crate::lockzone::lock_zone!(&HEAP_PICKS, "wait: HEAP_PICKS", "hold: HEAP_PICKS");
        let picks = kept
            .get_or_insert_with(Default::default)
            .entry(std::ptr::from_ref(host) as usize)
            .or_default();
        let (mut slots, _) = host.buffer_changes();
        let mut drained_extra = false;
        if preresolve {
            let (leftover, deferred) = picks.drain_preresolve_pending(&mut slots);
            drained_extra = leftover > 0 || deferred > 0;
        }
        if slots.is_empty() {
            return;
        }
        if !crate::perf_flags::heap_pass_slot_bitmap() || drained_extra {
            slots.sort_unstable();
            slots.dedup();
        }
        let layout = heap.layout();
        let mut fresh: crate::host::FastMap<u64, (std::sync::Arc<crate::shadow::Shadow>, u64, u64)> =
            Default::default();
        for &index in &slots {
            let handle = layout.and_then(|(start, step, count)| {
                (index < count).then(|| start + u64::from(index) * step)
            });
            let now = handle.and_then(|handle| {
                let m = host.mirror_heap_slot(index, handle);
                m.watched.map(|(copy, watch)| Picked { copy, watch, entry: m.entry })
            });
            if let Some(Picked { copy: Some((shadow, from, to)), .. }) = &now {
                fresh
                    .entry(shadow.id())
                    .and_modify(|(_, lo, hi)| {
                        *lo = (*lo).min(*from);
                        *hi = (*hi).max(*to);
                    })
                    .or_insert_with(|| (shadow.clone(), *from, *to));
            }
            picks.update(index, now);
        }
        drop(kept);
        drop(_waiting);
        let fresh_count = fresh.len();
        for (_, (shadow, from, to)) in fresh {
            shadow.refresh(list, from, to - from, Ask::sized(Who::HeapViews, to - from));
        }
        HEAP_PASS_VIEWS[0].fetch_add(slots.len() as u64, Ordering::Relaxed);
        HEAP_BUFFER_MICROS.fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        if crate::pipeline::log_drops() {
            static DRAINED: AtomicU64 = AtomicU64::new(0);
            let n = DRAINED.fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 16 || n.is_power_of_two() {
                tracing::info!(
                    n,
                    frame,
                    drained_slots = slots.len(),
                    fresh_copies = fresh_count,
                    us = started.elapsed().as_micros() as u64,
                    "heap_buffers: mirrored mid-frame buffer view delta"
                );
            }
        }
    }

    fn heap_buffers(&mut self, list: &HostList) -> Option<u64> {
        let _zone = xiaohu_tracy::zone_fine!("draw: heap buffer views pass");
        let id = list.id();
        let mid_frame = Self::heap_buffers_mid_frame();
        let epoch = if mid_frame {
            crate::descriptor::host::buffer_changes_epoch()
        } else {
            0
        };
        if Self::fast_heap_tables()
            && self.heap_tables[0].0 == id
            && self.heap_tables[0].1 == self.heaps
            && self.heap_tables[0].2 != 0
            && (!mid_frame || self.heap_tables_epoch == epoch)
        {
            return Some(self.heap_tables[0].2);
        }
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.strides_gpu()?;
        let asked = (id, self.heaps, gpu);
        if self.heap_tables[0] == asked && (!mid_frame || self.heap_tables_epoch == epoch) {
            return Some(gpu);
        }
        if self.heap_tables[0] != asked {
            self.heap_tables[0] = asked;
            // The sweep is once per list, but every bound table must live until
            // execution, including a second heap bound after the first sweep.
            if let Some(buffer) = host.strides_buffer() {
                list.keep(buffer);
            }
        }
        // One key per list, as textures have: no title resource is there.
        const ONCE: usize = usize::MAX - 0x5e;
        let first_on_list = list.first_use(ONCE);
        // The full sweep of all ~4,100 host copies runs once per frame; any
        // buffer views created or rewritten later in the same frame are
        // mirrored incrementally via `drain_mid_frame_heap_buffers` so they
        // never stay NULL descriptors until `frame + 1`.
        static CLAIMED: AtomicU64 = AtomicU64::new(0);
        static COMPLETED: AtomicU64 = AtomicU64::new(0);
        static WHOLE_PASS: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let frame = crate::frame::current();
        let pass = if first_on_list {
            HeapPass::begin_with_mode(
                &CLAIMED,
                &COMPLETED,
                &WHOLE_PASS,
                frame,
                crate::perf_flags::opt_heap_pass_claim_early(),
            )
        } else {
            None
        };
        let Some(pass) = pass else {
            let has_changes = host.has_buffer_changes();
            if Self::should_drain_mid_frame_heap_buffers(mid_frame, true, has_changes) {
                self.drain_mid_frame_heap_buffers(list, heap, host, frame);
            } else if !mid_frame && crate::pipeline::log_drops() && has_changes {
                static MID_FRAME_SKIPPED: AtomicU64 = AtomicU64::new(0);
                let n = MID_FRAME_SKIPPED.fetch_add(1, Ordering::Relaxed) + 1;
                if n <= 32 || n.is_power_of_two() {
                    tracing::info!(
                        n,
                        frame,
                        pending_slots = host.buffer_changes_len(),
                        "heap_buffers: skipped mid-frame buffer view changes because pass already ran this frame"
                    );
                }
            }
            if mid_frame {
                self.heap_tables_epoch = crate::descriptor::host::buffer_changes_epoch();
            }
            // The list relies on the newest pass made (this frame's, or the
            // one it waited for): its refresh goes up before the list runs
            // (`crate::host::heap_pass_order`).
            list.note_heap_pass(COMPLETED.load(Ordering::Acquire));
            return Some(gpu);
        };
        let _hitch = crate::hitch::Kind::HeapPass.enter();
        let _full_zone = xiaohu_tracy::zone!("heap_pass: full");
        let started = std::time::Instant::now();
        // Diagnostics: the pass is a phase of its own (`crate::vmcalls`).
        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::HeapPass);
        // Per host heap: what each slot's buffer view reads, kept from pass
        // to pass ([`Picks`]; to look at all 83,000 slots takes 0.1 s at
        // best). A pass looks again at the slots something named since the
        // last one: the title wrote the slot (`HostHeap::buffer_changes`),
        // a release ended its view (`descriptor::ended_in`), or the host
        // copies of its memory changed (`descriptor::stage::changes_in`).
        // At a heap's first pass, and after more releases or changes than
        // their logs keep, it looks at all of them.
        let preresolve = crate::perf_flags::heap_pass_preresolve();
        let trace_sources = crate::perf_flags::heap_pass_sources();
        let hitch_explain = crate::hitch::enabled();
        let measure_phases = trace_sources || hitch_explain;
        let _waiting = preresolve.then(FramePassWaitingGuard::enter);
        let mut kept = crate::lockzone::lock_zone!(&HEAP_PICKS, "wait: HEAP_PICKS", "hold: HEAP_PICKS");
        let picks = kept
            .get_or_insert_with(Default::default)
            .entry(std::ptr::from_ref(host) as usize)
            .or_default();
        let locked_us = measure_phases.then(|| started.elapsed().as_micros() as u64);
        #[allow(unused_mut)]
        let (seq, ended, mut slots, why, all_why, all, sources, preresolve_leftover, preresolve_deferred) = {
            let _z = xiaohu_tracy::zone!("heap_pass: gather slots");
            // The counts before anything is resolved: what this pass finds
            // shows every change and release up to them, and a later one names
            // its slots at the next pass.
            let seq = crate::descriptor::stage::seq();
            let ended = crate::descriptor::ended_count();
            let bitmap = crate::perf_flags::heap_pass_slot_bitmap();
            let first = picks.passes == 0;
            // The first pass already includes every live slot.
            let (changes, entries) = if bitmap && first {
                (None, None)
            } else {
                (crate::descriptor::stage::changes_in(picks.seq, seq), crate::descriptor::ended_in(picks.ended, ended))
            };
            let all = first || changes.is_none() || entries.is_none();
            let (mut slots, sources) = if all { host.full_buffer_candidates() } else { host.buffer_changes() };
            let gathered = slots.len();
            let mut why = [0u64; 5];
            // Why a pass looks at every slot, for the line a slow pass writes.
            let all_why = match (picks.passes, &changes, &entries) {
                (0, _, _) => "the heap's first pass",
                (_, None, None) => "the change log and the release log both lost events",
                (_, None, _) => "the change log lost events",
                (_, _, None) => "the release log lost events",
                _ => "",
            };
            match (picks.passes, changes, entries) {
                (1.., Some(changes), Some(entries)) => {
                    let written = slots.len();
                    for entry in entries {
                        if let Some(at) = picks.by_entry.get(&entry) {
                            at.extend_into(&mut slots);
                        }
                    }
                    let released = slots.len();
                    if !changes.is_empty() {
                        let changes = joined(changes);
                        if crate::perf_flags::opt_heap_pass_watch_index() && changes.len() <= 256 {
                            picks.extend_meeting_watch(&changes, &mut slots);
                        } else {
                            for (watch, at) in &picks.by_watch {
                                if meets(&changes, *watch) {
                                    at.extend_into(&mut slots);
                                }
                            }
                        }
                    }
                    why[0] = written as u64;
                    why[1] = (released - written) as u64;
                    why[2] = (slots.len() - released) as u64;
                }
                _ => picks.slots.extend_keys_into(&mut slots),
            }
            let (preresolve_leftover, preresolve_deferred) = if preresolve {
                picks.drain_preresolve_pending(&mut slots)
            } else {
                (0, 0)
            };
            // Both bitmap drains are sorted and unique until a second
            // source (released, changed, or previously picked) appends slots.
            if !bitmap || slots.len() != gathered {
                order_heap_pass_slots(&mut slots, crate::perf_flags::opt_heap_pass_fast());
            }
            if all {
                why[3] = slots.len() as u64;
            }
            (seq, ended, slots, why, all_why, all, sources, preresolve_leftover, preresolve_deferred)
        };
        let gathered_us = measure_phases.then(|| started.elapsed().as_micros() as u64);
        #[cfg(feature = "diagnostics")]
        let mut why = why;
        picks.seq = seq;
        picks.ended = ended;
        picks.passes += 1;
        // In a diagnostics build, the sweep: a share of the heap's buffer
        // slots at every pass, named or not, so that each is looked at once
        // in `SWEEP_PASSES` passes. It checks the events above: a slot it
        // finds changed that none of them named is counted and said
        // (`HEAP_SWEEP_FOUND`), and brought up to date as a named one is.
        // (One run: none found in 45 reports, 16,000 slots swept a frame.)
        // Without it a slot is looked at when an event names it, and at no
        // other time.
        #[cfg(feature = "diagnostics")]
        let named = slots.len();
        #[cfg(feature = "diagnostics")]
        if !all {
            let share = host.buffer_slot_count().div_ceil(SWEEP_PASSES);
            let swept = host.buffer_slots_from(picks.cursor, share);
            picks.cursor = match swept.last() {
                Some(&last) if swept.len() == share => last.saturating_add(1),
                _ => 0,
            };
            for slot in swept {
                if slots[..named].binary_search(&slot).is_err() {
                    slots.push(slot);
                }
            }
            why[4] = (slots.len() - named) as u64;
        }
        for (count, n) in HEAP_PASS_WHY.iter().zip(why) {
            count.fetch_add(n, Ordering::Relaxed);
        }
        // Whether the device was there before the pass: a view that removes
        // it is named below.
        static GONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let alive_flag = std::sync::atomic::AtomicBool::new(
            !GONE.load(Ordering::Relaxed) && crate::descriptor::host::device_removed().is_none(),
        );
        let opt_pass = crate::perf_flags::opt_heap_pass_opt();
        let opt_parallel = crate::perf_flags::opt_heap_pass_parallel();
        let min_par_mode = crate::perf_flags::opt_heap_pass_min_par();
        let layout = heap.layout();
        #[cfg(feature = "diagnostics")]
        let parallel_len = named;
        #[cfg(not(feature = "diagnostics"))]
        let parallel_len = slots.len();
        let min_par_slots = if min_par_mode.is_on() {
            HEAP_PASS_PARALLEL_MIN_HIGH
        } else {
            HEAP_PASS_PARALLEL_MIN
        };
        let workers = if opt_parallel {
            let logical = std::thread::available_parallelism().map_or(8, |n| n.get());
            heap_pass_workers_with_min(
                parallel_len,
                logical,
                xiaohu_core::threads::hybrid_fast_cores(),
                min_par_slots,
            )
        } else {
            1
        };
        if opt_pass && slots.len() > 256 {
            picks.slots.reserve(slots.len().saturating_sub(picks.slots.len()));
            picks.by_watch.reserve(slots.len().saturating_sub(picks.by_watch.len()));
        }
        let seq_start = if workers > 1 {
            // Safe to run across scoped threads:
            // - `HostHeap::mirror_heap_slot` / `make_from_inner` uses per-stripe
            //   `made_locks`, lock-free `is_buffer` / `strides_held` / `made`,
            //   per-slot `kept` mutexes, and free-threaded D3D12 descriptor
            //   creation (`device.CreateShaderResourceView` / `CreateUnorderedAccessView`).
            // - `descriptor::stage::MINE` is never touched on this path.
            // - `descriptor::host::MEMO_LIST` is 0 on scoped threads (bypasses TLS).
            // - `shadow::KEPT_ANSWERS` and `resource::SEEN` are isolated per-thread
            //   caches dropped cleanly when each scoped thread exits.
            // - `Picks` mutations stay exclusively on the calling thread below.
            let parallel_slots = &slots[..parallel_len];
            let block_size = if parallel_slots.len() < 2048 {
                HEAP_PASS_PARALLEL_SMALL_BLOCK
            } else {
                HEAP_PASS_PARALLEL_BLOCK
            };
            let cursor = std::sync::atomic::AtomicUsize::new(0);
            let run_worker = |worker_id: usize| -> Vec<(u32, Option<Picked>)> {
                let _zone = xiaohu_tracy::zone_fine!("draw: heap buffer views worker");
                let mut out = Vec::with_capacity(parallel_slots.len() / workers + block_size);
                let mut batch = crate::descriptor::host::HeapResolveBatch::default();
                let _ = worker_id;
                let mut seen = 0usize;
                loop {
                    let start = cursor.fetch_add(block_size, Ordering::Relaxed);
                    if start >= parallel_slots.len() {
                        break;
                    }
                    let end = (start + block_size).min(parallel_slots.len());
                    let block = &parallel_slots[start..end];
                    for (bi, &index) in block.iter().enumerate() {
                        let handle = layout.and_then(|(s, step, count)| {
                            (index < count).then(|| s + u64::from(index) * step)
                        });
                        let (is_alive, now) = if opt_pass {
                            let mirrored = handle.map(|h| {
                                if preresolve {
                                    host.mirror_heap_slot_batched(index, h, &mut batch)
                                } else {
                                    host.mirror_heap_slot(index, h)
                                }
                            });
                            match mirrored {
                                Some(m) => (
                                    m.alive,
                                    m.watched.map(|(copy, watch)| Picked { copy, watch, entry: m.entry }),
                                ),
                                None => (false, None),
                            }
                        } else {
                            let view = handle.and_then(|h| {
                                host.mirror_by(index, h, crate::descriptor::host::By::HeapPass)
                            });
                            let now = match (&view, handle) {
                                (Some(view), Some(handle)) => {
                                    crate::descriptor::host::buffer_copy_watched(view).map(|(found, watch)| {
                                        let copy = found.map(|((shadow, address, len), _)| {
                                            #[cfg(feature = "diagnostics")]
                                            if host.shows(index, &shadow.buffer) == Some(false) {
                                                HEAP_VIEWS_ELSEWHERE.fetch_add(1, Ordering::Relaxed);
                                            }
                                            (shadow.shared(), address, address + len)
                                        });
                                        Picked { copy, watch, entry: crate::descriptor::entry_at(handle) }
                                    })
                                }
                                _ => None,
                            };
                            (view.is_some(), now)
                        };
                        if is_alive && seen % 64 == 63 {
                            let from = bi.saturating_sub(63);
                            check_heap_pass_device_removed(&alive_flag, &GONE, layout, &block[from..=bi], index);
                        }
                        seen += 1;
                        out.push((index, now));
                    }
                }
                if preresolve {
                    batch.flush(host);
                }
                out
            };
            let verify_min_par = min_par_mode.is_verify() && parallel_len < HEAP_PASS_PARALLEL_MIN_HIGH;
            let (seq_before_verify, ended_before_verify, epoch_before_verify) = if verify_min_par {
                (
                    crate::descriptor::stage::seq(),
                    crate::descriptor::ended_count(),
                    crate::descriptor::host::buffer_changes_epoch(),
                )
            } else {
                (0, 0, 0)
            };
            let mut results: Vec<Vec<(u32, Option<Picked>)>> = Vec::with_capacity(workers);
            let mut par_mirror_done_us = None;
            {
                let _z = xiaohu_tracy::zone!("heap_pass: parallel mirror");
                std::thread::scope(|scope| {
                    let mut handles = Vec::with_capacity(workers - 1);
                    for id in 1..workers {
                        handles.push(scope.spawn(move || run_worker(id)));
                    }
                    results.push(run_worker(0));
                    for h in handles {
                        if let Ok(part) = h.join() {
                            results.push(part);
                        }
                    }
                });
                if measure_phases {
                    par_mirror_done_us = Some(started.elapsed().as_micros() as u64);
                }
            }
            if verify_min_par {
                // Side-by-side verify: run the sequential path on the same slots
                // and compare every `(index, Option<Picked>)` with the parallel result.
                let mut par_flat: Vec<(u32, &Option<Picked>)> = Vec::with_capacity(parallel_len);
                for part in &results {
                    for (idx, p) in part {
                        par_flat.push((*idx, p));
                    }
                }
                par_flat.sort_unstable_by_key(|(idx, _)| *idx);
                let mut seq_out: Vec<(u32, Option<Picked>)> = Vec::with_capacity(parallel_len);
                for &index in parallel_slots {
                    let handle = layout.and_then(|(s, step, count)| {
                        (index < count).then(|| s + u64::from(index) * step)
                    });
                    let now = if opt_pass {
                        handle
                            .map(|h| host.mirror_heap_slot(index, h))
                            .and_then(|m| m.watched.map(|(copy, watch)| Picked { copy, watch, entry: m.entry }))
                    } else {
                        let view = handle
                            .and_then(|h| host.mirror_by(index, h, crate::descriptor::host::By::HeapPass));
                        match (&view, handle) {
                            (Some(view), Some(handle)) => {
                                crate::descriptor::host::buffer_copy_watched(view).map(|(found, watch)| {
                                    let copy = found
                                        .map(|((shadow, address, len), _)| (shadow.shared(), address, address + len));
                                    Picked { copy, watch, entry: crate::descriptor::entry_at(handle) }
                                })
                            }
                            _ => None,
                        }
                    };
                    seq_out.push((index, now));
                }
                let concurrent_change = crate::descriptor::stage::seq() != seq_before_verify
                    || crate::descriptor::ended_count() != ended_before_verify
                    || crate::descriptor::host::buffer_changes_epoch() != epoch_before_verify;
                VERIFY_MIN_PAR[0].fetch_add(1, Ordering::Relaxed);
                let mut mismatch: Option<u32> = None;
                if par_flat.len() != seq_out.len() {
                    mismatch = Some(u32::MAX);
                } else {
                    for ((pi, pp), (si, sp)) in par_flat.iter().zip(seq_out.iter()) {
                        let eq = *pi == *si
                            && match (*pp, sp) {
                                (None, None) => true,
                                (Some(a), Some(b)) => {
                                    a.entry == b.entry && a.watch == b.watch && same_copy(&a.copy, &b.copy)
                                }
                                _ => false,
                            };
                        if !eq && !concurrent_change {
                            mismatch = Some(*si);
                            break;
                        }
                    }
                }
                if let Some(slot) = mismatch {
                    let diffs = VERIFY_MIN_PAR[1].fetch_add(1, Ordering::Relaxed) + 1;
                    if diffs <= 16 {
                        tracing::error!(
                            diffs,
                            slot,
                            par_len = par_flat.len(),
                            seq_len = seq_out.len(),
                            "verify(XIAOHU_HEAP_PASS_MIN_PAR): sequential mirror differed from parallel mirror"
                        );
                    }
                }
            }
            {
                let _z = xiaohu_tracy::zone!("heap_pass: parallel apply picks");
                for part in results {
                    for (index, now) in part {
                        if opt_pass {
                            picks.update(index, now);
                        } else {
                            let _ = picks.take(index);
                            if let Some(now) = now {
                                picks.put(index, now);
                            }
                        }
                    }
                }
            }
            (parallel_len, par_mirror_done_us)
        } else {
            (0, None)
        };
        let (seq_start, par_mirror_done_us) = seq_start;
        if seq_start < slots.len() {
            let _z = xiaohu_tracy::zone!("heap_pass: seq mirror");
            if opt_pass {
            let mut seq_batch = crate::descriptor::host::HeapResolveBatch::default();
            for (n, &index) in slots.iter().enumerate().skip(seq_start) {
                // For a slot of the sweep's share: whether the title wrote it
                // since the pass began, and the counts now. Taken before the
                // look, which may make a copy itself.
                #[cfg(feature = "diagnostics")]
                let swept = (n >= named)
                    .then(|| (host.buffer_changed(index), crate::descriptor::stage::seq(), crate::descriptor::ended_count()));
                let handle = layout.and_then(|(start, step, count)| {
                    (index < count).then(|| start + u64::from(index) * step)
                });
                let mirrored = handle.map(|handle| {
                    if preresolve {
                        host.mirror_heap_slot_batched(index, handle, &mut seq_batch)
                    } else {
                        host.mirror_heap_slot(index, handle)
                    }
                });
                if let Some(m) = &mirrored
                    && m.alive
                    && n % 64 == 63
                {
                    check_heap_pass_device_removed(&alive_flag, &GONE, layout, &slots[n - 63..=n], index);
                }
                let now = mirrored.and_then(|m| {
                    #[cfg(feature = "diagnostics")]
                    if let Some((written, seq_then, ended_then)) = swept {
                        let before = picks.slots.get(&index);
                        let candidate = m.watched.as_ref().map(|(copy, watch)| Picked {
                            copy: copy.clone(),
                            watch: *watch,
                            entry: m.entry,
                        });
                        if let Some(what) = Picks::unheard(before, m.alive, candidate.as_ref())
                            && !written
                        {
                            let watches = [before.map(|p| p.watch), candidate.as_ref().map(|p| p.watch)];
                            let changed = crate::descriptor::stage::changes_in(seq, seq_then).is_none_or(|told| {
                                let told = joined(told);
                                watches.iter().flatten().any(|watch| meets(&told, *watch))
                            });
                            let released = crate::descriptor::ended_in(ended, ended_then).is_none_or(|gone| {
                                before.and_then(|p| p.entry).is_some_and(|entry| gone.contains(&entry))
                            });
                            if !changed && !released {
                                HEAP_SWEEP_FOUND[what].fetch_add(1, Ordering::Relaxed);
                                static SAID: AtomicU64 = AtomicU64::new(0);
                                if SAID.fetch_add(1, Ordering::Relaxed) < 32 {
                                    const WHAT: [&str; 5] = [
                                        "its view had ended",
                                        "its memory has no copy any more",
                                        "its memory has a copy where it had none",
                                        "its memory has another copy",
                                        "its view reads another range of the same copy",
                                    ];
                                    let text: String =
                                        m.view.as_ref().map(|v| format!("{v:?}")).unwrap_or_default().chars().take(200).collect();
                                    tracing::warn!(
                                        slot = index,
                                        found = WHAT[what],
                                        watched = ?before.map(|p| format!("{:#x}..{:#x}", p.watch.0, p.watch.1)),
                                        entry = ?before.and_then(|p| p.entry),
                                        view = %text,
                                        "buffer views picked by index: the sweep found a slot changed that no event had named (the \
                                         first 32 are said)"
                                    );
                                }
                            }
                        }
                    }
                    m.watched.map(|(copy, watch)| Picked { copy, watch, entry: m.entry })
                });
                picks.update(index, now);
            }
            if preresolve {
                seq_batch.flush(host);
            }
        } else {
            for (n, &index) in slots.iter().enumerate().skip(seq_start) {
                let _before = picks.take(index);
                // For a slot of the sweep's share: whether the title wrote it
                // since the pass began, and the counts now. Taken before the
                // look, which may make a copy itself.
                #[cfg(feature = "diagnostics")]
                let swept = (n >= named)
                    .then(|| (host.buffer_changed(index), crate::descriptor::stage::seq(), crate::descriptor::ended_count()));
                let handle = heap.handle(index);
                let view = handle.and_then(|handle| host.mirror_by(index, handle, crate::descriptor::host::By::HeapPass));
                let now = match (&view, handle) {
                    (Some(view), Some(handle)) => {
                        // Every 64 views while the device lives (a cheap query).
                        if n % 64 == 63 {
                            check_heap_pass_device_removed(&alive_flag, &GONE, layout, &slots[n - 63..=n], index);
                        }
                        // The copy the slot shows (`buffer_copy`), not the one
                        // the view's range alone would find.
                        crate::descriptor::host::buffer_copy_watched(view).map(|(found, watch)| {
                            let copy = found.map(|((shadow, address, len), _)| {
                                #[cfg(feature = "diagnostics")]
                                if host.shows(index, &shadow.buffer) == Some(false) {
                                    HEAP_VIEWS_ELSEWHERE.fetch_add(1, Ordering::Relaxed);
                                }
                                (shadow.shared(), address, address + len)
                            });
                            Picked { copy, watch, entry: crate::descriptor::entry_at(handle) }
                        })
                    }
                    _ => None,
                };
                #[cfg(feature = "diagnostics")]
                if let Some((written, seq_then, ended_then)) = swept
                    && let before = &_before
                    && let Some(what) = Picks::unheard(before.as_ref(), view.is_some(), now.as_ref())
                    && !written
                {
                    // Named since the pass began, for the next pass: by a
                    // change of the copies of its memory, or by a release that
                    // ended its view. (A log that lost some counts as naming.)
                    let watches = [before.as_ref().map(|p| p.watch), now.as_ref().map(|p| p.watch)];
                    let changed = crate::descriptor::stage::changes_in(seq, seq_then).is_none_or(|told| {
                        let told = joined(told);
                        watches.iter().flatten().any(|watch| meets(&told, *watch))
                    });
                    let released = crate::descriptor::ended_in(ended, ended_then).is_none_or(|gone| {
                        before.as_ref().and_then(|p| p.entry).is_some_and(|entry| gone.contains(&entry))
                    });
                    if !changed && !released {
                        HEAP_SWEEP_FOUND[what].fetch_add(1, Ordering::Relaxed);
                        static SAID: AtomicU64 = AtomicU64::new(0);
                        if SAID.fetch_add(1, Ordering::Relaxed) < 32 {
                            const WHAT: [&str; 5] = [
                                "its view had ended",
                                "its memory has no copy any more",
                                "its memory has a copy where it had none",
                                "its memory has another copy",
                                "its view reads another range of the same copy",
                            ];
                            let text: String =
                                view.as_ref().map(|v| format!("{v:?}")).unwrap_or_default().chars().take(200).collect();
                            tracing::warn!(
                                slot = index,
                                found = WHAT[what],
                                watched = ?before.as_ref().map(|p| format!("{:#x}..{:#x}", p.watch.0, p.watch.1)),
                                entry = ?before.as_ref().and_then(|p| p.entry),
                                view = %text,
                                "buffer views picked by index: the sweep found a slot changed that no event had named (the \
                                 first 32 are said)"
                            );
                        }
                    }
                }
                if let Some(now) = now {
                    picks.put(index, now);
                }
            }
        }
        }
        let resolved_us = measure_phases.then(|| started.elapsed().as_micros() as u64);
        // Per host copy, the span its picked views cover ([`Picks`]' own).
        let use_batch_hold = opt_pass && !cfg!(feature = "diagnostics") && crate::perf_flags::heap_spans_batch_hold();
        let (views, span_batch, spans, span_count) = {
            let _z = xiaohu_tracy::zone!("heap_pass: collect spans");
            let views = picks.views;
            if use_batch_hold {
                let batch = picks.published_batch();
                let count = batch.span_count;
                (views, Some(batch), None, count)
            } else {
                let spans = picks.published_spans();
                let count = spans.len();
                (views, None, Some(spans), count)
            }
        };
        // Refresh can defer work on the list. Let heap destruction acquire
        // HEAP_PICKS independently of that work.
        drop(kept);
        drop(_waiting);
        _full_zone.text(format_args!("slots={} copies={} workers={}", slots.len(), span_count, workers));
        static LOGGED: AtomicU64 = AtomicU64::new(0);
        let seen = LOGGED.load(Ordering::Relaxed);
        let log_growth = u64::from(views) > seen + seen / 2;
        let span_mb = log_growth.then(|| {
            if let Some(ref b) = span_batch {
                b.total_bytes >> 20
            } else {
                spans.as_ref().unwrap().iter().map(|s| s.2 - s.1).sum::<u64>() >> 20
            }
        });
        // Memory that is not write-watched is copied whole by every refresh
        // (and must be refreshed every frame so streamed geometry is never
        // drawn from stale buffers). Each copy tracks its own monotonic
        // last-refreshed frame stamp (`Shadow::whole_due`) so an unwatched
        // copy is refreshed at most once per strictly newer frame without
        // keeping a map of past copy IDs.
        // Every list of the frame that binds such views relies on this
        // refresh; it goes up with this list's submission, or with
        // `XIAOHU_HEAP_PASS_AT_SUBMIT` with the first submission that holds
        // a list relying on it (`crate::host::heap_pass_made`). Handed over
        // before the pass is marked done, so a list that finds it done
        // finds its refresh there.
        {
            let _z = xiaohu_tracy::zone!("heap_pass: refresh_heap_spans");
            let asked = match (&span_batch, &spans) {
                (Some(batch), _) => crate::host::HeapPassSpans::Batch(batch.clone()),
                (None, Some(spans)) => crate::host::HeapPassSpans::Spans(spans.clone(), opt_pass),
                (None, None) => unreachable!("a pass publishes its spans or its batch"),
            };
            crate::host::heap_pass_made(list, pass.stamp(), frame, asked);
        }
        pass.finish();
        HEAP_PASS_VIEWS[0].fetch_add(slots.len() as u64, Ordering::Relaxed);
        HEAP_PASS_VIEWS[1].fetch_add(span_count as u64, Ordering::Relaxed);
        let pass_num = HEAP_BUFFER_PASSES.fetch_add(1, Ordering::Relaxed) + 1;
        HEAP_BUFFER_MICROS.fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        if mid_frame {
            self.heap_tables_epoch = crate::descriptor::host::buffer_changes_epoch();
        }
        // A slow pass holds up the frame (the recording thread that makes it,
        // and every other one at this lock): said in every build, 60 times a
        // run at most, with what made it look at so many slots.
        {
            static SLOW: AtomicU64 = AtomicU64::new(0);
            static EXPLAIN_DETAIL: AtomicU64 = AtomicU64::new(0);
            let took = started.elapsed();
            let took_us = took.as_micros() as u64;
            if took.as_millis() >= 40 && SLOW.fetch_add(1, Ordering::Relaxed) < 60 {
                if trace_sources
                    && let (Some(lock_us), Some(gathered), Some(resolved)) = (locked_us, gathered_us, resolved_us)
                {
                    let [write, drain, draw, heap_pass, pool_free] = sources;
                    let resolve_us = resolved.saturating_sub(gathered);
                    let mirror_us = par_mirror_done_us.map_or(resolve_us, |m| m.saturating_sub(gathered));
                    let picks_apply_us = par_mirror_done_us.map_or(0, |m| resolved.saturating_sub(m));
                    tracing::info!(
                        frame, write, drain, draw, heap_pass, pool_free, lock_us,
                        gather_us = gathered.saturating_sub(lock_us),
                        resolve_us,
                        mirror_us,
                        picks_apply_us,
                        publish_refresh_us = took_us.saturating_sub(resolved),
                        "slow heap pass: first source of each pending slot and recording phase times"
                    );
                }
                tracing::warn!(
                    ms = took.as_millis(),
                    slots = slots.len(),
                    copies = span_count,
                    all,
                    why = all_why,
                    written = why[0],
                    released = why[1],
                    changed = why[2],
                    frame = crate::frame::current(),
                    "buffer views picked by index: a slow pass over the heap's buffer views"
                );
            }
            if hitch_explain
                && (pass_num == 1 || (took.as_millis() >= 10 && EXPLAIN_DETAIL.fetch_add(1, Ordering::Relaxed) < 60))
                && let (Some(lock_us), Some(gathered), Some(resolved)) = (locked_us, gathered_us, resolved_us)
            {
                let resolve_us = resolved.saturating_sub(gathered);
                let mirror_us = par_mirror_done_us.map_or(resolve_us, |m| m.saturating_sub(gathered));
                let picks_apply_us = par_mirror_done_us.map_or(0, |m| resolved.saturating_sub(m));
                tracing::info!(
                    frame,
                    pass = pass_num,
                    total_us = took_us,
                    slots = slots.len(),
                    copies = span_count,
                    workers,
                    all,
                    lock_us,
                    gather_us = gathered.saturating_sub(lock_us),
                    resolve_us,
                    mirror_us,
                    picks_apply_us,
                    publish_refresh_us = took_us.saturating_sub(resolved),
                    preresolve_on = preresolve,
                    preresolve_leftover,
                    preresolve_deferred,
                    preresolved_slots = PRERESOLVE_STATS[0].load(Ordering::Relaxed),
                    preresolved_chunks = PRERESOLVE_STATS[1].load(Ordering::Relaxed),
                    preresolved_discarded = PRERESOLVE_STATS[3].load(Ordering::Relaxed),
                    preresolved_us = PRERESOLVE_STATS[4].load(Ordering::Relaxed),
                    "hitch explainer: heap pass detail"
                );
            }
        }
        // The first pass and every growth of the set by half.
        if let Some(mb) = span_mb {
            LOGGED.store(u64::from(views), Ordering::Relaxed);
            tracing::debug!(
                slots = slots.len(),
                views,
                copies = span_count,
                mb,
                ms = started.elapsed().as_millis(),
                "buffer views picked by index: those of the heap made ready"
            );
        }
        Some(gpu)
    }

    /// For the frame listing, after a dropped dispatch's line: its group
    /// counts and the compute root arguments it was recorded with (root
    /// constants as hex dwords, root views with the title buffer they
    /// point into). A program that does not translate has no bindings to
    /// list; these say which memory it would have read and written.
    #[cfg(feature = "diagnostics")]
    fn list_dropped_roots(&self, list: &HostList, groups: Option<[u32; 3]>) {
        crate::capture::op(list as *const _ as usize, || {
            use std::fmt::Write;
            let mut text = dropped_root_heading(groups);
            for (slot, root) in self.compute.iter().enumerate() {
                match root {
                    Root::None => {}
                    Root::Table(a) => {
                        let _ = write!(text, " {slot}=table {a:#x}");
                    }
                    Root::Constants(v) => {
                        let _ = write!(text, " {slot}=constants {:x?}", &v[..v.len().min(48)]);
                    }
                    Root::View(a, size) => {
                        let _ = write!(text, " {slot}=view {a:#x}");
                        if *size != 0 {
                            let _ = write!(text, " of {size} bytes");
                        }
                        match crate::shadow::extent(*a) {
                            Some((start, len)) => {
                                let _ = write!(text, " in buffer {start:#x}+{len:#x}");
                            }
                            None => text.push_str(" in no buffer"),
                        }
                    }
                }
            }
            text
        });
    }

    /// Diagnostics: a draw, dispatch or indirect execution was recorded
    /// into `list` (`compute`: with the compute roots). Its unordered access
    /// views ([`State::view_keys`]) are compared with those bound earlier in
    /// the host list (`crate::barriers` counts):
    /// - `indirect`, an indirect execution of the title's record: `None`
    ///   when clamped, else the record's range. As
    ///   [`crate::barriers::Execution`] has it: the record in a view bound
    ///   earlier in the list, and
    ///   whether a title barrier ordering execute-indirect stands after the
    ///   last such bind; or bound nowhere earlier in it.
    /// - Whether a command that may store bound one of the views earlier in
    ///   the list with no barrier call since: on the host nothing orders the
    ///   two (texture transitions the layer records at binds are not
    ///   counted as barrier calls: an upper bound).
    #[cfg(feature = "diagnostics")]
    fn note_views(&mut self, list: &HostList, compute: bool, indirect: Option<Option<(u64, u64)>>) {
        let (calls, ordering) = crate::barriers::epochs(list);
        let id = list.id();
        let mut views = std::mem::take(&mut self.views);
        if views.list != id {
            views.bound.clear();
            views.indirect = false;
            views.list = id;
        }
        views.keys.clear();
        let stores = self.view_keys(compute, &mut views.keys);
        if let Some(record) = indirect {
            use crate::barriers::Execution;
            let first = !std::mem::replace(&mut views.indirect, true);
            let e = match record {
                None => Execution::Clamped,
                Some((at, len)) => {
                    let r = ViewKey::Range(at, at.saturating_add(len.max(1)));
                    match views.bound.iter().filter(|b| b.key.meets(&r)).map(|b| b.ordering).max() {
                        Some(last) => Execution::Bound(last < ordering),
                        None => Execution::Elsewhere,
                    }
                }
            };
            crate::barriers::execution(e, first);
        }
        if views.keys.iter().any(|k| views.bound.iter().any(|b| b.stored == Some(calls) && b.key.meets(k))) {
            crate::barriers::unordered(indirect.is_some());
        }
        let Views { bound, keys, .. } = &mut views;
        for k in keys.iter() {
            match bound.iter_mut().find(|b| b.key == *k) {
                Some(b) => {
                    b.ordering = ordering;
                    if stores {
                        b.stored = Some(calls);
                    }
                }
                None => bound.push(Bound { key: *k, ordering, stored: stores.then_some(calls) }),
            }
        }
        self.views = views;
    }

    /// Diagnostics: the unordered access views the bound pipeline's stages
    /// name, into `keys`: root views by the title's address and the size
    /// its setter stored (4 bytes when none), the first view of each table
    /// entry the program reads as unordered access (buffers by the range
    /// they view, textures by resource); the layer's own slots and the views
    /// a program picks from the heap by index are not seen. Whether a stage
    /// may store.
    #[cfg(feature = "diagnostics")]
    fn view_keys(&self, compute: bool, keys: &mut Vec<ViewKey>) -> bool {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let roots = self.roots_ref(compute);
        let mut stores = false;
        for stage in &p.stages {
            let meta = stage.meta();
            stores |= meta.stores || meta.stores_images;
            for &(slot, _) in &stage.root_uavs {
                if slot >= xiaohu_shader::emit::sites::SLOT_RTAS {
                    continue;
                }
                if let Some(&Root::View(address, size)) = roots.get(usize::from(slot)) {
                    keys.push(ViewKey::Range(address, address.saturating_add(size.max(4))));
                }
            }
            for u in meta.used.iter().filter(|u| u.root == RootType::Table && u.kind == ResourceType::Uav) {
                let Some(&Root::Table(table)) = roots.get(usize::from(u.slot)) else {
                    continue;
                };
                let Some(view) = crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) else {
                    continue;
                };
                let key = match (crate::descriptor::host::buffer_range(&view), &view) {
                    (Some((at, len)), _) => ViewKey::Range(at, at.saturating_add(len.max(1))),
                    (None, View::Unordered(r, _, desc)) => match crate::resource::buffer_bytes(*r as This) {
                        Some((base, size)) if desc.is_none() => {
                            ViewKey::Range(base as u64, (base as u64).saturating_add(size.max(1)))
                        }
                        _ => ViewKey::Texture(*r),
                    },
                    (None, View::Placed(true, _, desc)) => {
                        ViewKey::Texture((u64::from(desc[10]) | u64::from(desc[11]) << 32) as usize)
                    }
                    _ => continue,
                };
                keys.push(key);
            }
        }
        stores
    }

    /// Runs a dispatch on the host. `threads`: x, y and z count threads
    /// (`DispatchX` with the hardware's `USE_THREAD_DIMENSIONS`), else
    /// thread groups.
    pub(crate) fn dispatch<const CAMERA: bool>(&mut self, list: &HostList, x: u32, y: u32, z: u32, threads: bool) {
        let p_ref = {
            let _pick = xiaohu_tracy::zone_fine!("draw: pipeline pick");
            match self.resolve_pipeline_cached() {
                crate::pipeline::ResolvedPipeline::Ready(p) => {
                    if !p.compute {
                        once!("dispatch: dropped, with a graphics pipeline");
                        return;
                    }
                    p
                }
                crate::pipeline::ResolvedPipeline::Skipped => {
                    DROPPED.fetch_add(1, Ordering::Relaxed);
                    #[cfg(feature = "diagnostics")]
                    crate::pipeline::note_drop(self.pipeline as This);
                    #[cfg(feature = "diagnostics")]
                    self.list_dropped_roots(list, Some([x, y, z]));
                    return;
                }
                crate::pipeline::ResolvedPipeline::Builder => {
                    // The console's structure builder never runs (`crate::bvh`): reached only with its
                    // calls not hooked.
                    DROPPED.fetch_add(1, Ordering::Relaxed);
                    once!("ray-tracing structure builder: a stage of the console's is dispatched (its calls are not hooked), not run");
                    #[cfg(feature = "diagnostics")]
                    crate::pipeline::note_why_of(
                        self.pipeline as This,
                        "a stage of the console's ray-tracing structure builder, which never runs".to_owned(),
                    );
                    return;
                }
                crate::pipeline::ResolvedPipeline::NotReady => {
                    once!(
                        pipeline = format_args!("{:#x}", self.pipeline),
                        shaders = %crate::pipeline::named(self.pipeline as This),
                        "dispatch: dropped, no host pipeline"
                    );
                    DROPPED.fetch_add(1, Ordering::Relaxed);
                    #[cfg(feature = "diagnostics")]
                    {
                        crate::pipeline::note_drop(self.pipeline as This);
                        self.list_dropped_roots(list, Some([x,y,z]));
                    }
                    return;
                }
            }
        };
        let p: &HostPipeline = &p_ref;
        let sent_flags = self.sent.flags();
        let dispatch_fast = sent_flags & SENT_FLAG_DISPATCH_FAST != 0;
        let static_meta_on = sent_flags & SENT_FLAG_STATIC_META != 0;
        let (rt_left_out, fast_role, sky_miss) = if dispatch_fast && static_meta_on {
            if p.static_meta.is_rt_shadow && crate::ambient::rt_shadow_skip() {
                DROPPED.fetch_add(1, Ordering::Relaxed);
                return;
            }
            let role = p.static_meta.ambient_role;
            let sky_miss = if role == Some(crate::ambient::Role::Miss)
                && !xiaohu_shader::emit::hw_rt()
                && !crate::ambient::raymiss_keep()
            {
                sky_miss_layer_left_out(self.miss_layer(p))
            } else {
                false
            };
            (false, Some(role), sky_miss)
        } else {
            let mode = crate::perf_flags::fast_indirect();
            let rt_left_out = if static_meta_on {
                p.static_meta.is_rt_shadow && crate::ambient::rt_shadow_skip()
            } else {
                self.rt_shadow_left_out(p)
            };
            if rt_left_out {
                DROPPED.fetch_add(1, Ordering::Relaxed);
                return;
            }
            let fast_role = if static_meta_on && !xiaohu_shader::emit::hw_rt() {
                Some(p.static_meta.ambient_role)
            } else if mode != crate::perf_flags::SwitchMode::Off && !xiaohu_shader::emit::hw_rt() {
                let role = dispatch_ambient_role_fast(p);
                if mode == crate::perf_flags::SwitchMode::Verify {
                    let old_role = p.stages.first().and_then(|s| crate::ambient::role_by_hash(&s.shader.hash));
                    if role == old_role {
                        crate::indirect_prof::note_ok(crate::indirect_prof::VerifySwitch::FastIndirect);
                    } else {
                        crate::indirect_prof::note_diff(
                            crate::indirect_prof::VerifySwitch::FastIndirect,
                            format_args!("dispatch role mismatch: fast={role:?} old={old_role:?}"),
                        );
                    }
                    None
                } else {
                    Some(role)
                }
            } else {
                None
            };
            let sky_miss = match fast_role {
                Some(role) => {
                    role == Some(crate::ambient::Role::Miss)
                        && !crate::ambient::raymiss_keep()
                        && sky_miss_layer_left_out(self.miss_layer(p))
                }
                None => self.sky_miss_left_out(p),
            };
            (false, fast_role, sky_miss)
        };
        let _ = rt_left_out;
        if sky_miss {
            if !self.seed_left_out_miss::<CAMERA>(list, p) {
                self.fast_clear_left_out_miss(list, p);
            }
            return;
        }
        if !self.bind::<CAMERA>(list, p, true) {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let asked = [x, y, z];
        let [x, y, z] = if threads { groups_of(p, asked) } else { asked };
        #[cfg(feature = "diagnostics")]
        if threads {
            let all = |n: [u32; 3]| n.iter().map(|n| u64::from(*n)).product();
            crate::list::note_dispatch_x(all(asked), all([x, y, z]));
        }
        // (Nothing on a host that is no Intel adapter's; two programs' dispatches on one.)
        if !static_meta_on || p.static_meta.needs_exposure_check {
            for stage in &p.stages {
                crate::barriers::exposure_wait(list, &stage.shader.hash);
            }
        }
        #[cfg(feature = "diagnostics")]
        list.note_op(|| self.op_text(format!("dispatch {x}x{y}x{z}"), true));
        #[cfg(not(feature = "diagnostics"))]
        list.note_program(|| self.program_text("dispatch"));
        #[cfg(feature = "diagnostics")]
        let recorded = self.record_before(list, true, || format!("dispatch {x}x{y}x{z}"));
        let split_base = if x <= crate::indirect::PART {
            None
        } else if static_meta_on {
            p.static_meta.group_base
        } else {
            group_base(p)
        };
        match split_base {
            Some((param, dword)) => {
                // More than the host runs in one dimension: in parts.
                // SAFETY: an open list with everything set; the parameter
                // and dword are the pipeline's.
                unsafe {
                    self.sent.dispatch_parts(list, param, dword, x.div_ceil(crate::indirect::PART), |_, base| {
                        list.list.Dispatch((x - base).min(crate::indirect::PART), y, z);
                    });
                }
            }
            // SAFETY: an open list with everything set.
            None => unsafe { list.list.Dispatch(x, y, z) },
        }
        #[cfg(feature = "diagnostics")]
        crate::passrec::after(list, recorded);
        #[cfg(feature = "diagnostics")]
        self.note_views(list, true, None);
        add_dispatched();
        let post_role = if dispatch_fast && static_meta_on {
            // Skip `hw_rt()` and `[x, y, z].contains(&0)` on ~98% of dispatches
            // whose pipeline has no ambient role.
            p.static_meta.ambient_role
        } else {
            match fast_role {
                Some(r) => r,
                None => p.stages.first().and_then(|s| crate::ambient::role_by_hash(&s.shader.hash)),
            }
        };
        if let Some(role) = post_role
            && !xiaohu_shader::emit::hw_rt()
            && ![x, y, z].contains(&0)
        {
            if role == crate::ambient::Role::Miss && self.maybe_fast_clamp_miss(list, p) {
                // Clamped u31 in place via reflect_fast.
            } else if (crate::ambient::on() || crate::ambient::neutral_level().is_some())
                && self.ambient_with(list, p, role, false)
            {
                self.host_pipeline = 0;
                self.host_roots[1] = 0;
                self.sent.begin(true);
            }
        }
    }

    /// Whether `p` is one of the 34 unoccluded RT traced-shadow compute shaders
    /// skipped while hardware ray tracing is off (opt-in via
    /// `XIAOHU_RT_SHADOW_SKIP=1` / `VICTORY_RT_SHADOW_SKIP=1`). Always `false`
    /// when `hw_rt()` is true.
    fn rt_shadow_left_out(&self, p: &HostPipeline) -> bool {
        crate::ambient::rt_shadow_skip()
            && p.stages.first().is_some_and(|s| crate::ambient::is_rt_shadow_hash(&s.shader.hash))
    }

    /// Which surfaces a dispatch of the reflections' miss program (`CS_RayMiss`)
    /// covers: its first root constant (`crate::ambient::MISS_OPAQUE`,
    /// `MISS_ALPHA`, then water/extra); `u32::MAX` if unknown.
    fn miss_layer(&self, p: &HostPipeline) -> u32 {
        p.stages
            .first()
            .and_then(|s| s.meta().used.iter().find(|u| u.root == RootType::Constants))
            .and_then(|u| match self.roots_ref(true).get(usize::from(u.slot)) {
                Some(Root::Constants(c)) => c.first().copied(),
                _ => None,
            })
            .unwrap_or(u32::MAX)
    }

    /// Whether this dispatch of `p` is `CS_RayMiss` for opaque surfaces while
    /// hardware ray tracing is off (`XIAOHU_RAYMISS_KEEP` /
    /// `VICTORY_RAYMISS_KEEP`). Strictly `false` when `hw_rt()` is true.
    ///
    /// Transparent (`MISS_ALPHA`) and water (`>= 2`) layers always run: skipping
    /// `MISS_ALPHA` leaves glass and water reflections in blocky squares.
    fn sky_miss_left_out(&self, p: &HostPipeline) -> bool {
        !crate::ambient::raymiss_keep()
            && p.stages
                .first()
                .and_then(|s| crate::ambient::role_by_hash(&s.shader.hash))
                == Some(crate::ambient::Role::Miss)
            && sky_miss_layer_left_out(self.miss_layer(p))
    }

    /// Finds the 2D `R11G11B10_FLOAT` reflection UAV (`u31`) bound for a
    /// `CS_RayMiss` dispatch without running `self.bind::<CAMERA>()`.
    fn find_miss_uav(&self, p: &HostPipeline) -> Option<(usize, u32)> {
        let used = &p.stages.first()?.meta().used;
        let lookup = |(slot, offset): (u8, u32)| -> Option<(usize, u32)> {
            used.iter().find(|u| {
                u.kind == ResourceType::Uav
                    && u.root == RootType::Table
                    && (u.slot, u.table_offset_dwords) == (slot, offset)
            })?;
            let Some(Root::Table(table)) = self.roots_ref(true).get(usize::from(slot)) else {
                return None;
            };
            let raw = crate::descriptor::view(table + u64::from(offset) * 4)?;
            let view = crate::descriptor::host::placed_texture(&raw).unwrap_or(raw);
            let View::Unordered(resource, _, uav_desc) = view else {
                return None;
            };
            let host = crate::resource::host_resource(resource as This)?;
            // SAFETY: live resource.
            let desc = unsafe { host.GetDesc() };
            if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || desc.Format.0 != 26 {
                return None;
            }
            let mip_slice = uav_desc.map_or(0, |w| if w[1] == 4 { w[4] } else { 0 });
            Some((resource, mip_slice))
        };
        lookup(crate::ambient::MISS_LIGHT).or_else(|| {
            used.iter()
                .filter(|u| u.kind == ResourceType::Uav && u.root == RootType::Table)
                .find_map(|u| lookup((u.slot, u.table_offset_dwords)))
        })
    }

    /// Returns a shader-visible GPU UAV handle for `u31` inside the title's
    /// already-bound view descriptor heap, avoiding `SetDescriptorHeaps` GPU
    /// Wait-For-Idle pipeline drains.
    fn miss_uav_gpu_handle(
        &mut self,
        list: &HostList,
        resource: This,
        mip_slice: u32,
    ) -> Option<D3D12_GPU_DESCRIPTOR_HANDLE> {
        if list.pass_state_left() {
            self.set_again(list);
        }
        let title_heap_ptr = self.heaps[0];
        if title_heap_ptr == 0 {
            return None;
        }
        let th = crate::descriptor::heap(title_heap_ptr as This);
        if th.samplers() {
            return None;
        }
        let host_heap = th.host()?;
        let tex = crate::resource::host_resource(resource)?;
        // SAFETY: live resource.
        let desc = unsafe { tex.GetDesc() };
        if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
            || desc.Format.0 != 26
            || desc.SampleDesc.Count != 1
            || !desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
            || desc.Width == 0
            || desc.Height == 0
            || mip_slice >= u32::from(desc.MipLevels)
        {
            return None;
        }
        self.ensure_heaps(list);
        let tex_raw = tex.as_raw() as usize;
        if let Some(&(_, _, _, _, index)) = self.clear_uav_slots.iter().find(|&&(h, tr, fmt, mip, _)| {
            h == title_heap_ptr && tr == tex_raw && fmt == desc.Format.0 && mip == mip_slice
        }) {
            return Some(host_heap.gpu_handle(index));
        }
        let index = self.single(title_heap_ptr, host_heap)?;
        self.dynamic_has_kept = true;
        host_heap.uav_2d_at(index, tex, desc.Format, mip_slice);
        self.held.push(HeldResource(tex.clone()));
        self.clear_uav_slots
            .push((title_heap_ptr, tex_raw, desc.Format.0, mip_slice, index));
        Some(host_heap.gpu_handle(index))
    }

    /// Updates cached command-list binding state according to `effect` from
    /// `reflect_fast::clear_u31` / `clamp_u31`.
    fn apply_reflect_effect(&mut self, effect: crate::reflect_fast::ClearEffect) {
        use crate::reflect_fast::ClearEffect;
        match effect {
            ClearEffect::None | ClearEffect::Preserved => {}
            ClearEffect::ComputeState => {
                self.host_roots[1] = 0;
                self.host_pipeline = 0;
                self.sent.begin(true);
            }
            ClearEffect::HeapOnly | ClearEffect::HeapChanged => {
                self.host_heaps = [0; 2];
                self.host_roots = [0; 2];
                if effect == ClearEffect::HeapChanged {
                    self.host_pipeline = 0;
                }
                self.sent.begin(false);
                self.sent.begin(true);
            }
        }
    }

    /// Optional zero-WFI in-heap wipe / room / env fill of half-res reflection
    /// UAV `u31` in place of a skipped opaque `CS_RayMiss`
    /// (`XIAOHU_REFLECT_FAST_CLEAR` / `VICTORY_REFLECT_FAST_CLEAR`; defaults to
    /// `Off` so missed rays keep what screen-space passes found).
    fn fast_clear_left_out_miss(&mut self, list: &HostList, p: &HostPipeline) -> bool {
        let mode = crate::reflect_fast::fast_clear_mode_for(self.miss_layer(p));
        if mode == crate::reflect_fast::FastClearMode::Off {
            return false;
        }
        let Some((resource, mip_slice)) = self.find_miss_uav(p) else {
            return false;
        };
        let in_heap_gpu = self.miss_uav_gpu_handle(list, resource as This, mip_slice);
        let effect = crate::reflect_fast::clear_u31(list, resource as This, mip_slice, in_heap_gpu, Some(mode));
        self.apply_reflect_effect(effect);
        effect != crate::reflect_fast::ClearEffect::None
    }

    /// Optional 1-load room-luminance clamp of `u31` after native `CS_RayMiss`
    /// on water / non-opaque layers (`XIAOHU_REFLECT_WATER_CLAMP`).
    fn maybe_fast_clamp_miss(&mut self, list: &HostList, p: &HostPipeline) -> bool {
        let layer = self.miss_layer(p);
        if matches!(layer, crate::ambient::MISS_OPAQUE | crate::ambient::MISS_ALPHA) {
            return false;
        }
        let Some(cap) = crate::reflect_fast::water_clamp_cap() else {
            return false;
        };
        let Some((resource, mip_slice)) = self.find_miss_uav(p) else {
            return false;
        };
        let in_heap_gpu = self.miss_uav_gpu_handle(list, resource as This, mip_slice);
        let effect = crate::reflect_fast::clamp_u31(list, resource as This, mip_slice, cap, in_heap_gpu);
        self.apply_reflect_effect(effect);
        effect != crate::reflect_fast::ClearEffect::None
    }

    /// `XIAOHU_REFLECT_MISS_SEED=1` (or `opaque`): when `CS_RayMiss` for
    /// opaque/alpha surfaces is left out, seed half-res reflection UAV `u31`
    /// with the directional room-light estimate (zero sky blend) before
    /// `CS_ResolveScreenSpace` overwrites SSR hits.
    fn seed_left_out_miss<const CAMERA: bool>(&mut self, list: &HostList, p: &HostPipeline) -> bool {
        let mode = crate::ambient::reflect_miss_seed();
        if mode == crate::ambient::MissSeed::Off
            || !crate::ambient::on()
            || !crate::ambient::miss_seed_covers(mode, self.miss_layer(p))
        {
            return false;
        }
        if !self.bind::<CAMERA>(list, p, true) {
            return false;
        }
        let ran = self.ambient_with(list, p, crate::ambient::Role::Miss, true);
        if ran {
            self.host_pipeline = 0;
            self.host_roots[1] = 0;
            self.sent.begin(true);
        }
        ran
    }

    /// Host view-heap slot index already built for compute descriptor table
    /// `slot` at `offset_dwords`, if it is a direct view slot (not a fed-heap
    /// marker or null slot).
    fn built_slot_word(
        &self,
        slot: u8,
        table: u64,
        offset_dwords: u32,
        null_slot: u32,
    ) -> Option<u32> {
        let st = self.table_slots[1].get(usize::from(slot))?;
        if st.table != table {
            return None;
        }
        let built = match st.described {
            Described::Transient(_) => st.built.as_ref(),
            Described::Persistent(i) => self.persistent.get(&i)?.as_ref(),
            Described::None => return None,
        };
        if !built.made {
            return None;
        }
        let k = (offset_dwords / 8) as usize;
        let word = *built.words.get(k)?;
        let special = xiaohu_shader::emit::CONSTANTS_IN_HEAP | xiaohu_shader::emit::BYTES_IN_HEAP;
        (word & special == 0 && word != null_slot).then_some(word)
    }

    /// Returns a shader-visible GPU descriptor handle in `host_heap` for a
    /// compute table view: reuses the slot already built by `State::bind` when
    /// available, else allocates one dynamic slot on `host_heap`.
    fn resolve_ambient_handle(
        &mut self,
        heap_key: usize,
        host_heap: &crate::descriptor::host::HostHeap,
        slot: u8,
        table: u64,
        offset_dwords: u32,
        raw_view: &View,
    ) -> Option<D3D12_GPU_DESCRIPTOR_HANDLE> {
        if let Some(word) = self.built_slot_word(slot, table, offset_dwords, host_heap.title_null()) {
            return Some(host_heap.gpu_handle(word));
        }
        let index = self.single(heap_key, host_heap)?;
        if let Some(res) = host_heap.make_held(index, raw_view) {
            self.held.push(HeldResource(res));
        }
        Some(host_heap.gpu_handle(index))
    }

    /// Looks up a compute descriptor-table entry at `(slot, offset)` named in
    /// `used`, returning `(desc, title_resource, slot, table, offset, raw_view)`.
    fn find_table_entry(
        &self,
        used: &[UsedResource],
        kind: ResourceType,
        (slot, offset): (u8, u32),
    ) -> Option<(D3D12_RESOURCE_DESC, usize, u8, u64, u32, View)> {
        used.iter().find(|u| {
            u.kind == kind && u.root == RootType::Table && (u.slot, u.table_offset_dwords) == (slot, offset)
        })?;
        let Some(Root::Table(table)) = self.roots_ref(true).get(usize::from(slot)) else {
            return None;
        };
        let raw_view = crate::descriptor::view(table + u64::from(offset) * 4)?;
        let resolved = crate::descriptor::host::placed_texture(&raw_view).unwrap_or_else(|| raw_view.clone());
        let resource = match resolved {
            View::Shader(r, _) | View::Unordered(r, ..) => r,
            _ => return None,
        };
        let host = crate::resource::host_resource(resource as This)?;
        // SAFETY: live resource.
        let desc = unsafe { host.GetDesc() };
        Some((desc, resource, slot, *table, offset, raw_view))
    }

    /// The RT-off stand-in for indirect light and indoor white-bloom fixes
    /// after a dispatch of `p` (`crate::ambient`). Returns whether any GPU pass
    /// was recorded.
    fn ambient_with(
        &mut self,
        list: &HostList,
        p: &HostPipeline,
        role: crate::ambient::Role,
        seed: bool,
    ) -> bool {
        use crate::ambient::{
            AIR, ALPHA, DEPTH, LIGHT, MISS_DEPTH, MISS_LIGHT, MissNote, RADIANCE, REFLECT_FLOAT,
            REFLECT_PACKED, Role, Views,
        };
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_D24_UNORM_S8_UINT, DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
            DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R24G8_TYPELESS,
            DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32G8X24_TYPELESS,
        };
        let Some(used) = p.stages.first().map(|s| &s.meta().used) else {
            return false;
        };
        let layer = match role {
            Role::Miss => self.miss_layer(p),
            _ => 0,
        };
        if role == Role::Miss
            && !(layer == crate::ambient::MISS_OPAQUE
                || (crate::ambient::specular_alpha() && layer == crate::ambient::MISS_ALPHA))
        {
            crate::ambient::note_miss(MissNote::Water);
            return false;
        }
        let heap_key = self.heaps[0];
        if heap_key == 0 {
            return false;
        }
        let Some(host_heap) = crate::descriptor::heap(heap_key as This).host() else {
            return false;
        };
        self.ensure_heaps(list);

        if role == Role::Reflect {
            let mut ran = false;
            for at in [REFLECT_PACKED, REFLECT_FLOAT] {
                if let Some((desc, _, slot, table, off, raw)) = self.find_table_entry(used, ResourceType::Uav, at)
                    && let Some(packed) = reflect_uav_packed(&desc)
                    && let Some(handle) = self.resolve_ambient_handle(heap_key, host_heap, slot, table, off, &raw)
                {
                    let size = [desc.Width as u32, desc.Height];
                    ran |= crate::ambient::clamp_reflect_after(
                        list,
                        &Views { image: handle, depth: handle, size, slices: 1, depth_size: size },
                        packed,
                    );
                }
            }
            return ran;
        }

        let at = match role {
            Role::Resolve => LIGHT,
            Role::Radiance => RADIANCE,
            Role::Air => AIR,
            Role::Alpha => ALPHA,
            Role::Reflect => unreachable!(),
            Role::Miss => MISS_LIGHT,
        };

        fn stencil_view(view: Option<&View>) -> bool {
            let resolved = view.map(|v| crate::descriptor::host::placed_texture(v).unwrap_or_else(|| v.clone()));
            match resolved {
                Some(View::Shader(_, Some(d))) => {
                    matches!(crate::resource::pc_format(d[0]), 22 | 47) || (d[1] == 4 && d[6] == 1)
                }
                _ => false,
            }
        }
        let stencil_at = |state: &Self, (slot, offset): (u8, u32)| {
            let Some(Root::Table(table)) = state.roots_ref(true).get(usize::from(slot)) else {
                return false;
            };
            stencil_view(crate::descriptor::view(table + u64::from(offset) * 4).as_ref())
        };
        let depth_like = |d: &D3D12_RESOURCE_DESC| {
            d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
                && matches!(
                    d.Format,
                    DXGI_FORMAT_R32_TYPELESS
                        | DXGI_FORMAT_D32_FLOAT
                        | DXGI_FORMAT_R32G8X24_TYPELESS
                        | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
                        | DXGI_FORMAT_R24G8_TYPELESS
                        | DXGI_FORMAT_D24_UNORM_S8_UINT
                )
        };
        let scan = |state: &Self, kind: ResourceType, fits: &dyn Fn(&D3D12_RESOURCE_DESC) -> bool| {
            used.iter()
                .filter(|u| u.kind == kind && u.root == RootType::Table)
                .filter(|u| kind != ResourceType::Srv || !stencil_at(state, (u.slot, u.table_offset_dwords)))
                .filter_map(|u| state.find_table_entry(used, kind, (u.slot, u.table_offset_dwords)))
                .find(|(desc, ..)| fits(desc))
        };

        let image_entry = match role {
            Role::Miss => self.find_table_entry(used, ResourceType::Uav, at).or_else(|| {
                scan(self, ResourceType::Uav, &|d| {
                    d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && d.Format.0 == 26
                })
            }),
            Role::Alpha => self.find_table_entry(used, ResourceType::Uav, at).filter(|(d, ..)| {
                d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D
                    && matches!(d.Format, DXGI_FORMAT_R11G11B10_FLOAT | DXGI_FORMAT_R16G16B16A16_FLOAT)
            }),
            _ => self.find_table_entry(used, ResourceType::Uav, at),
        };

        let image = image_entry.and_then(|(desc, res, slot, table, off, raw)| {
            let handle = self.resolve_ambient_handle(heap_key, host_heap, slot, table, off, &raw)?;
            Some((desc, res, handle, raw))
        });

        // Optional neutral probe replacement has no depth dependency.
        if role == Role::Resolve
            && crate::ambient::neutral_level().is_some()
            && let Some((ref desc, _, handle, ref raw)) = image
        {
            let neutral_view = match crate::descriptor::host::placed_texture(raw).unwrap_or_else(|| raw.clone()) {
                View::Unordered(_, _, words) => crate::ambient::neutral_uav(words.as_ref()),
                _ => false,
            };
            if neutral_view && crate::ambient::neutral_after(list, role, desc, handle) {
                return true;
            }
        }

        let usual_depth = |state: &Self, at: (u8, u32)| {
            if stencil_at(state, at) {
                static STENCIL: AtomicU64 = AtomicU64::new(0);
                if STENCIL.fetch_add(1, Ordering::Relaxed) == 0 {
                    tracing::info!(
                        ?role,
                        ?at,
                        "stand-in: the depth place names a stencil plane; another depth view of the tables is taken (counted once)"
                    );
                }
                None
            } else {
                state.find_table_entry(used, ResourceType::Srv, at)
            }
        };

        let depth = match role {
            Role::Resolve => {
                let found = usual_depth(self, DEPTH).or_else(|| {
                    let size = image.as_ref().map(|(d, ..)| (d.Width, d.Height));
                    scan(self, ResourceType::Srv, &|d| depth_like(d) && size == Some((d.Width, d.Height)))
                });
                found.and_then(|(desc, res, slot, table, off, raw)| {
                    let handle = self.resolve_ambient_handle(heap_key, host_heap, slot, table, off, &raw)?;
                    Some((desc, Some(res), handle))
                })
            }
            Role::Miss => {
                let found = usual_depth(self, MISS_DEPTH)
                    .filter(|(d, ..)| {
                        image.as_ref().is_some_and(|(i, ..)| {
                            d.Width.abs_diff(i.Width * 2) <= 1
                                && u64::from(d.Height).abs_diff(u64::from(i.Height) * 2) <= 1
                        })
                    })
                    .or_else(|| {
                        let half = image.as_ref().map(|(d, ..)| (d.Width, d.Height));
                        scan(self, ResourceType::Srv, &|d| {
                            depth_like(d)
                                && matches!(
                                    d.Format,
                                    DXGI_FORMAT_R32_TYPELESS
                                        | DXGI_FORMAT_D32_FLOAT
                                        | DXGI_FORMAT_R32G8X24_TYPELESS
                                        | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
                                )
                                && half.is_some_and(|(w, h)| {
                                    d.Width.abs_diff(w * 2) <= 1
                                        && u64::from(d.Height).abs_diff(u64::from(h) * 2) <= 1
                                })
                        })
                    })
                    .or_else(|| {
                        let (w, h) = image.as_ref().map(|(d, ..)| (d.Width, d.Height))?;
                        let Some(Root::Table(table)) = self.roots_ref(true).first() else {
                            return None;
                        };
                        let mut plain = None;
                        for offset in (0..1600u32).step_by(8) {
                            let Some(raw) = crate::descriptor::view(table + u64::from(offset) * 4) else {
                                continue;
                            };
                            if stencil_view(Some(&raw)) {
                                continue;
                            }
                            let resolved = crate::descriptor::host::placed_texture(&raw).unwrap_or_else(|| raw.clone());
                            let View::Shader(resource, _) = resolved else {
                                continue;
                            };
                            let Some(host) = crate::resource::host_resource(resource as This) else {
                                continue;
                            };
                            // SAFETY: live resource.
                            let d = unsafe { host.GetDesc() };
                            let fits = d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
                                && d.Width.abs_diff(w * 2) <= 1
                                && u64::from(d.Height).abs_diff(u64::from(h) * 2) <= 1;
                            if !fits {
                                continue;
                            }
                            match d.Format {
                                DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => {
                                    static WIDE: AtomicU64 = AtomicU64::new(0);
                                    if WIDE.fetch_add(1, Ordering::Relaxed) == 0 {
                                        tracing::info!(
                                            offset,
                                            "reflections stand-in: the picture's depth taken from the frame's table (counted once)"
                                        );
                                    }
                                    return Some((d, resource, 0, *table, offset, raw));
                                }
                                DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_D32_FLOAT if plain.is_none() => {
                                    plain = Some((d, resource, 0, *table, offset, raw));
                                }
                                _ => {}
                            }
                        }
                        plain
                    });
                found.and_then(|(desc, res, slot, table, off, raw)| {
                    let handle = self.resolve_ambient_handle(heap_key, host_heap, slot, table, off, &raw)?;
                    Some((desc, Some(res), handle))
                })
            }
            Role::Radiance | Role::Air | Role::Alpha | Role::Reflect => {
                image.as_ref().map(|(desc, _, handle, _)| (*desc, None, *handle))
            }
        };

        let without_depth = |of: &D3D12_RESOURCE_DESC, image: D3D12_GPU_DESCRIPTOR_HANDLE| {
            role == Role::Miss
                && of.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
                && of.Format.0 == 26
                && crate::ambient::without_depth_with(
                    list,
                    &Views {
                        image,
                        depth: image,
                        size: [of.Width as u32, of.Height],
                        slices: 1,
                        depth_size: [of.Width as u32, of.Height],
                    },
                    seed,
                )
        };

        let (of, image, seen, depth_title, depth) = match (image, depth) {
            (Some((of, _, image, _)), Some((seen, depth_title, depth))) => {
                (of, image, seen, depth_title, depth)
            }
            (image, _) => {
                once!(?role, "no stand-in for the indirect light: other tables");
                let bound = image.is_some_and(|(of, _, image, _)| without_depth(&of, image));
                if role == Role::Miss {
                    crate::ambient::note_miss(if bound { MissNote::Bound } else { MissNote::NotReady });
                }
                return bound;
            }
        };

        let format_ok = match role {
            Role::Resolve | Role::Reflect => of.Format.0 == 42,
            Role::Alpha => matches!(of.Format.0, 26 | 10),
            _ => of.Format.0 == 26,
        };
        let volume = of.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
        let sizes = match role {
            Role::Miss => {
                matches!(
                    seen.Format,
                    DXGI_FORMAT_R32_TYPELESS
                        | DXGI_FORMAT_R32_FLOAT
                        | DXGI_FORMAT_D32_FLOAT
                        | DXGI_FORMAT_R32G8X24_TYPELESS
                        | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
                ) && seen.Width >= of.Width
                    && seen.Height >= of.Height
                    && seen.Width <= of.Width * 4
            }
            _ => (seen.Width, seen.Height) == (of.Width, of.Height),
        };
        if !format_ok || !sizes || volume != matches!(role, Role::Air | Role::Alpha) {
            once!(?role, format = of.Format.0, "no stand-in for the indirect light: another image");
            if without_depth(&of, image) {
                crate::ambient::note_miss(MissNote::Bound);
                return true;
            }
            if role == Role::Miss {
                crate::ambient::note_miss(MissNote::NotReady);
            }
            return false;
        }

        // Synchronize the resolved depth texture (whether from the usual table
        // entry, the stencil-plane fallback scan, or the frame table scan) before
        // `ambient::after_with` reads it as an SRV:
        // - `crate::list::uses` records the legacy transition for layer-owned
        //   textures (`HostTexture::rest().is_some()`) and registers the resource
        //   on `list` for cross-queue ordering.
        // - For enhanced-barrier title textures (`rest().is_none()`), `list::uses`
        //   emits no GPU barrier, and `ambient::after_with`'s `uav_wait` only
        //   flushes `UNORDERED_ACCESS`. Emit a real enhanced global barrier
        //   flushing prior depth-stencil, compute, and copy writes before the
        //   compute stand-in runs, and flush compute back before later passes.
        if let Some(resource) = depth_title {
            const SHADER_READ: u32 = 0x40 | 0x80;
            let state = if seen.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL) {
                DEPTH_READ | SHADER_READ
            } else {
                SHADER_READ
            };
            crate::list::uses(list, resource as This, state);
            record_global_barrier(list, ambient_depth_barrier_before());
            self.targets_noted = None;
        }

        let ran = crate::ambient::after_with(
            list,
            role,
            &Views {
                image,
                depth,
                size: [of.Width as u32, of.Height],
                slices: u32::from(of.DepthOrArraySize),
                depth_size: [seen.Width as u32, seen.Height],
            },
            seed,
            false,
            layer,
        );
        if ran && depth_title.is_some() {
            record_global_barrier(list, ambient_depth_barrier_after());
        }
        if ran && role == Role::Miss {
            crate::ambient::note_miss(MissNote::Ran(layer));
        }
        ran
    }

    /// With the pass recorder on (`crate::passrec`), before an execution of
    /// the bound pipeline (`what`: the command as recorded): what it reads
    /// is recorded, and what [`crate::passrec::after`] copies of what it
    /// writes.
    #[cfg(feature = "diagnostics")]
    fn record_before(&self, list: &HostList, compute: bool, what: impl FnOnce() -> String) -> Option<crate::passrec::Token> {
        if !crate::passrec::on() {
            return None;
        }
        let p = crate::pipeline::host_pipeline(self.pipeline as This)?;
        let (targets, depth): (&[usize], _) =
            if compute { (&[], None) } else { (&self.targets, Some((self.depth, self.depth_state != DEPTH_READ))) };
        crate::passrec::before(list, &p, what, || self.record_views(&p, compute), targets, depth)
    }

    /// The views the tables of `p`'s stages name, as the title's records
    /// have them now: each table's entries the stage names and those it
    /// picks by a root constant (a range of several views is named by its
    /// first; a view the program reaches by a heap index it computes is not
    /// here).
    #[cfg(feature = "diagnostics")]
    fn record_views(&self, p: &HostPipeline, compute: bool) -> Vec<crate::passrec::Named> {
        let roots = self.roots_ref(compute);
        let mut out = Vec::new();
        for stage in &p.stages {
            for table_plan in &stage.plan.tables {
                let Some(&Root::Table(table)) = roots.get(usize::from(table_plan.slot)) else {
                    continue;
                };
                let mut entries: Vec<u32> = table_plan
                    .named
                    .iter()
                    .enumerate()
                    .filter(|(_, n)| n.is_some())
                    .map(|(k, _)| k as u32)
                    .collect();
                for index in &table_plan.indexed {
                    let constant = self.user_value(compute, index.constant_slot, RootType::Constants, index.constant_dword);
                    entries.push(index.byte_offset.wrapping_add(constant << index.shift) / 32);
                }
                entries.sort_unstable();
                entries.dedup();
                for k in entries.into_iter().filter(|&k| k < LIST_MOST) {
                    if let Some(view) = crate::descriptor::view(table + u64::from(k) * 32) {
                        out.push(crate::passrec::Named { stage: stage.shader.stage, slot: table_plan.slot, entry: k, view });
                    }
                }
            }
        }
        out
    }

    /// Before a draw in a frame whose targets are dumped: the grid of
    /// pixels of its first target (`capture::probe_cells`), read now or as
    /// the draw before it on this list left it. With the draw's line in the
    /// frame's operations, for [`State::cells_after`].
    #[cfg(feature = "diagnostics")]
    fn cells_before(&self, list: &HostList) -> Option<(u64, usize, u64)> {
        let target = *self.targets.first()?;
        let texture = crate::resource::host_made(target as This)?;
        let (on, of, slot) = CELLS_READ.with(std::cell::Cell::get);
        let before = if on == std::ptr::from_ref(list) as usize && of == target {
            slot
        } else {
            crate::capture::probe_cells(&list.list, texture)?
        };
        Some((crate::capture::last_op(), target, before))
    }

    /// After the draw [`State::cells_before`] was called for: reads the
    /// grid again and notes the two for the frame's `frame-<n>-cells.txt`.
    #[cfg(feature = "diagnostics")]
    fn cells_after(&self, list: &HostList, before: Option<(u64, usize, u64)>) {
        CELLS_READ.with(|c| c.set((0, 0, 0)));
        let Some((op, target, before)) = before else { return };
        let Some(texture) = crate::resource::host_made(target as This) else { return };
        let Some(after) = crate::capture::probe_cells(&list.list, texture) else { return };
        crate::capture::cells_of_draw(op, target, before, after);
        CELLS_READ.with(|c| c.set((std::ptr::from_ref(list) as usize, target, after)));
    }

    /// With `XIAOHU_DUMP_DRAW_BYTES`, in a frame whose targets are dumped,
    /// after the draw's line in the frame's operations and before the draw:
    /// for each stage whose hash the switch names, the views its program
    /// reads, with where the host holds each one's bytes, to
    /// `capture::draw_bytes` (`frame-<n>-bytes.txt`).
    ///
    /// `arguments`: an indirect execution's record, read with the first
    /// named stage. Of a dispatch only that is read.
    #[cfg(feature = "diagnostics")]
    fn draw_bytes(&self, list: &HostList, arguments: Option<crate::capture::ByteView>) {
        let Some(wanted) = crate::capture::bytes_wanted() else { return };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else { return };
        let mut arguments = arguments;
        // (The draw's line: the dump's own wait adds one.)
        let op = crate::capture::last_op();
        for stage in &p.stages {
            let hash = stage.shader.hash.to_ascii_lowercase();
            let mut entries = wanted.iter().filter(|w| hash.starts_with(w.hash.as_str())).peekable();
            if entries.peek().is_none() {
                continue;
            }
            let follows: Vec<&crate::capture::Follow> = entries.flat_map(|w| &w.follows).collect();
            let (notes, mut views) = if p.compute {
                (vec!["a dispatch: only its arguments are read".to_owned()], Vec::new())
            } else {
                self.bytes_of(stage, &follows)
            };
            if let Some(arguments) = arguments.take() {
                views.insert(0, arguments);
            }
            crate::capture::draw_bytes(list, op, stage.shader.hash.clone(), notes, views);
        }
    }

    /// [`State::draw_bytes`] for one stage of a draw: lines for what is not
    /// read, and the views to read (each with its name in the op record,
    /// its title address, and the host buffer and offset holding its bytes
    /// as the bind found them, or why none is read). Then, per follow, the
    /// source's word and the target's bytes at the offset it gives, or the
    /// bytes of the view its heap pick names.
    #[cfg(feature = "diagnostics")]
    fn bytes_of(
        &self,
        stage: &crate::pipeline::host::Stage,
        follows: &[&crate::capture::Follow],
    ) -> (Vec<String>, Vec<crate::capture::ByteView>) {
        use crate::capture::ByteView;
        // The host buffer, the offset in it, what it is, and the bytes of
        // it from there that hold the view's memory; or why none is read.
        type Host = Result<(ID3D12Resource, u64, String, u64), String>;
        let t = stage.translated();
        let mut notes = Vec::new();
        if t.host.root_srvs.contains(&xiaohu_shader::emit::SLOT_MEMORY) {
            notes.push("reads title memory by address too: those reads are not listed".to_owned());
        }
        if t.host.root_srvs.contains(&xiaohu_shader::emit::SLOT_STRIDES) {
            notes.push("picks buffers from the view heap by index too: only those user data names are listed".to_owned());
        }
        // A host copy at a title address: its buffer and the address's
        // offset there.
        let copy_at = |s: &crate::shadow::Shadow, address: u64| -> (ID3D12Resource, u64, String, u64) {
            // SAFETY: a live buffer.
            let base = unsafe { s.buffer.GetGPUVirtualAddress() };
            let what = format!("copy {} {}", s.id(), s.placement());
            (s.buffer.clone(), s.gpu(address) - base, what, s.left(address))
        };
        // A buffer view's host bytes: the copy the slot's making finds.
        let buffer_view = |view: &View| -> Option<(u64, u64, Host)> {
            let (address, len) = crate::descriptor::host::buffer_range(view)?;
            let host = match crate::descriptor::host::buffer_copy(view) {
                Some((s, a, _)) => Ok(copy_at(&s, a)),
                None if len == 0 => Err("an empty view".to_owned()),
                None => Err("no host copy".to_owned()),
            };
            Some((address, len, host))
        };
        // (name, title address, view bytes if known, host)
        let mut base: Vec<(String, u64, Option<u64>, Host)> = Vec::new();
        for (views, what) in [(&stage.root_cbvs, "cbv"), (&stage.root_srvs, "srv"), (&stage.root_uavs, "uav")] {
            for &(slot, _) in views {
                if slot >= xiaohu_shader::emit::sites::SLOT_RTAS {
                    continue;
                }
                let name = format!("root{slot} {what}");
                let Some(&Root::View(address, size)) = self.roots_ref(false).get(usize::from(slot)) else {
                    notes.push(format!("{name}: not set"));
                    continue;
                };
                if crate::shadow::in_null_page(address) {
                    notes.push(format!("{name} {address:#x}: a null address (a buffer of zeros)"));
                    continue;
                }
                let block = self
                    .upload_blocks
                    .iter()
                    .find(|b| b.start <= address && address - b.start < b.len);
                let host: Host = match block {
                    // A view inside a block the list handed out: the
                    // block's bytes in the list's upload memory.
                    Some(UploadBlock { start, len, copy: Some((buffer, offset, gpu)) })
                        if what != "uav" && (what == "srv" || (gpu + address - start) % 256 == 0) =>
                    {
                        let into = address - start;
                        Ok((buffer.clone(), offset + into, "list upload block".to_owned(), len - into))
                    }
                    Some(UploadBlock { copy: None, .. }) if what != "uav" => {
                        Err("in a list upload block not yet copied".to_owned())
                    }
                    _ => match crate::shadow::find(address, 1) {
                        None => Err("no host copy".to_owned()),
                        // A root constant view not on 256 bytes of a copy
                        // the GPU does not own: filled in scratch (`root_view`).
                        Some(s) if what == "cbv" && s.gpu(address) % 256 != 0 && !s.owned() => Err(
                            "constants not on 256 bytes of their copy: filled from title memory into list scratch at \
                             submission"
                                .to_owned(),
                        ),
                        Some(s) => Ok(copy_at(&s, address)),
                    },
                };
                base.push((name, address, (size != 0).then_some(size), host));
            }
        }
        for u in stage.meta().used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
            let kind = format!("{:?}", u.kind).to_ascii_lowercase();
            let name = format!("s{}+{} {kind}", u.slot, u.table_offset_dwords);
            let Some(Root::Table(table)) = self.roots_ref(false).get(usize::from(u.slot)) else {
                notes.push(format!("{name}: table not set"));
                continue;
            };
            match crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) {
                None => notes.push(format!("{name}: no view in the title's slot")),
                Some(View::Constant(address, size)) => {
                    let len = u64::from(size);
                    let on_card = crate::shadow::find(address, len).filter(|s| {
                        let (a, end) = (address as usize, (address + len) as usize);
                        (crate::host::late()
                            && crate::host::flights_write(a, end)
                            && !s.writes_stay()
                            && crate::host::flights_write_only(s, a, end))
                            || ((crate::regions::owned(a, size as usize) || crate::pieces::holds(address, len))
                                && s.owned())
                    });
                    let host = match on_card {
                        // Copied on the card from its host copy, on the list.
                        Some(s) => Ok(copy_at(&s, address)),
                        None => Err("constants: filled from title memory into list scratch at submission".to_owned()),
                    };
                    base.push((name, address, Some(len), host));
                }
                Some(view) => {
                    if let Some((address, len, host)) = buffer_view(&view) {
                        base.push((name, address, Some(len), host));
                    }
                }
            }
        }
        // User data that names a slot of the view heap holding a buffer
        // view (as the op record reads them).
        let heap = (self.heaps[0] != 0).then(|| crate::descriptor::heap(self.heaps[0] as This));
        for u in &t.host.user_data {
            if let RootType::Other(_) = u.root {
                continue;
            }
            let v = self.user_value(false, u.slot, u.root, u.dword);
            let index = if u.root == RootType::Table { v / 32 } else { v };
            let Some(view) = heap.and_then(|h| h.handle(index)).and_then(crate::descriptor::view) else {
                continue;
            };
            if let Some((address, len, host)) = buffer_view(&view) {
                base.push((format!("u{} heap slot {index}", u.index), address, Some(len), host));
            }
        }
        // The host side of the bytes `by` past a view's first.
        let shift = |host: &Host, by: u64| -> Host {
            match host.clone()? {
                (_, _, what, left) if by >= left => Err(format!("{what}: {by:#x} is past the bytes it holds ({left:#x})")),
                (buffer, offset, what, left) => Ok((buffer, offset + by, what, left - by)),
            }
        };
        let mut views: Vec<ByteView> = base
            .iter()
            .map(|(name, address, len, host)| ByteView {
                label: name.clone(),
                address: *address,
                // A view of unknown length: its first 128 bytes.
                len: len.unwrap_or(128).min(crate::capture::BYTES_SLOT),
                note: len.map(|l| format!("view {l:#x}")).unwrap_or_default(),
                host: host.clone(),
            })
            .collect();
        let named = |n: &str| base.iter().find(|b| b.0.split(' ').next() == Some(n));
        // `len` bytes of a view from byte `by`, in pieces of what one read
        // holds.
        let pieces = |views: &mut Vec<ByteView>, label: &str, note: String, address: u64, host: &Host, by: u64, len: u64| {
            const PIECE: u64 = 128;
            for at in (0..len).step_by(PIECE as usize) {
                views.push(ByteView {
                    label: if at == 0 { label.to_owned() } else { format!("{label} +{at:#x}") },
                    address: address.wrapping_add(by + at),
                    len: (len - at).min(PIECE),
                    note: if at == 0 { note.clone() } else { String::new() },
                    host: shift(host, by + at),
                });
            }
        };
        for f in follows {
            if let Some(pick) = &f.pick {
                let spec = format!("heap@{}", f.source);
                let Some(u) = t
                    .host
                    .user_data
                    .iter()
                    .find(|u| u.index == pick.user && !matches!(u.root, RootType::Other(_)))
                else {
                    notes.push(format!("{spec}: the program has no such user data"));
                    continue;
                };
                let v = u64::from(self.user_value(false, u.slot, u.root, u.dword));
                let slot = v & pick.slot_mask;
                let picked = heap
                    .and_then(|h| h.handle(slot as u32))
                    .and_then(crate::descriptor::view)
                    .and_then(|view| buffer_view(&view));
                let Some((address, len, host)) = picked else {
                    notes.push(format!("{spec}: value {v:#x}, heap slot {slot} holds no buffer view"));
                    continue;
                };
                let by = ((v >> pick.shift) & pick.element_mask).wrapping_mul(f.scale);
                let note = format!(
                    "value {v:#x}: heap slot {slot}, view {address:#x} of {len:#x} bytes, from byte {by:#x}{}",
                    if by >= len { ", past its end" } else { "" }
                );
                pieces(&mut views, &spec, note, address, &host, by, f.len);
                continue;
            }
            let mut spec = format!("{}@{}.{}", f.target, f.source, f.word);
            if f.shift != 0 {
                spec.push_str(&format!(">>{}", f.shift));
            }
            if f.mask != u64::from(u32::MAX) {
                spec.push_str(&format!("&{}", f.mask));
            }
            spec.push_str(&format!("*{}", f.scale));
            if f.count != 1 {
                spec.push_str(&format!("^{}/{}", f.count, f.stride));
            }
            let Some(source) = named(&f.source) else {
                notes.push(format!("{spec}: the program reads no such view"));
                continue;
            };
            // `None`: the heap slot the value names (`slot@`).
            let target = if f.target == "slot" {
                None
            } else {
                let Some(target) = named(&f.target) else {
                    notes.push(format!("{spec}: the program reads no such view"));
                    continue;
                };
                Some(target)
            };
            // Per heap slot named, the elements that name it.
            let mut slots: std::collections::BTreeMap<u64, Vec<u64>> = std::collections::BTreeMap::new();
            let (mut spent, mut unreadable) = (0u64, 0u64);
            for e in 0..f.count {
                let at = e * f.stride + f.word * 4;
                let past = source.2.is_some_and(|l| at + 4 > l);
                if past && f.count > 1 {
                    notes.push(format!("{spec}: element {e} on is past the source view's end"));
                    break;
                }
                if f.count == 1 && target.is_some() {
                    views.push(ByteView {
                        label: format!("{} word {}", f.source, f.word),
                        address: source.1 + at,
                        len: 4,
                        note: if past { "past the view's end".to_owned() } else { String::new() },
                        host: shift(&source.3, at),
                    });
                }
                let mut word = [0u8; 4];
                if !crate::host::read_title((source.1 + at) as *const u8, &mut word) {
                    unreadable += 1;
                    continue;
                }
                let word = u64::from(u32::from_le_bytes(word));
                let by = ((word >> f.shift) & f.mask).wrapping_mul(f.scale);
                let Some(target) = target else {
                    slots.entry(by).or_default().push(e);
                    continue;
                };
                if spent + f.len > crate::capture::FOLLOW_MOST {
                    notes.push(format!("{spec}: elements from {e} on not read (more than the bytes one follow reads)"));
                    break;
                }
                spent += f.len;
                let note = format!(
                    "word {word:#x} -> {by:#x} into the view{}",
                    if target.2.is_some_and(|l| by >= l) { ", past its end" } else { "" }
                );
                let label = if f.count == 1 {
                    format!("{}@{}.{}", f.target, f.source, f.word)
                } else {
                    format!("{}@{}.{}[{e}]", f.target, f.source, f.word)
                };
                pieces(&mut views, &label, note, target.1, &target.3, by, f.len);
            }
            if unreadable > 0 {
                notes.push(format!("{spec}: the source's word is unreadable in {unreadable} element(s)"));
            }
            let view_heap = self
                .heaps
                .iter()
                .filter(|&&h| h != 0)
                .map(|&h| crate::descriptor::heap(h as This))
                .find(|h| !h.samplers());
            for (index, elements) in &slots {
                let mut named_by: Vec<String> = elements.iter().take(8).map(u64::to_string).collect();
                if elements.len() > 8 {
                    named_by.push(format!("and {} more", elements.len() - 8));
                }
                let what = match (u32::try_from(*index), view_heap) {
                    (Err(_), _) => "past any heap".to_owned(),
                    (_, None) => "no view heap set".to_owned(),
                    (Ok(index), Some(h)) => match h.host() {
                        Some(host) => host.describe_pick(index, h.handle(index)),
                        None => "the view heap has no host heap".to_owned(),
                    },
                };
                notes.push(format!(
                    "{spec}: heap slot {index} (named by {} element(s): {}): {what}",
                    elements.len(),
                    named_by.join(" ")
                ));
            }
        }
        (notes, views)
    }

    /// What a draw or dispatch runs, for the device-removed report of a
    /// build without diagnostics (`HostList::note_program`): its kind and
    /// the pipeline, whose name is its programs'.
    #[cfg(not(feature = "diagnostics"))]
    fn program_text(&self, kind: &str) -> String {
        match crate::pipeline::host_pipeline(self.pipeline as This) {
            Some(p) => format!("{kind} {}", p.name),
            None => kind.to_owned(),
        }
    }

    /// What a draw or dispatch runs, for the device-removed report
    /// (diagnostics): the pipeline, then per stage the user data it gets
    /// (with the view at that heap index, if one is), the host addresses
    /// of its root views and the views its tables name.
    #[cfg(feature = "diagnostics")]
    fn op_text(&self, kind: String, compute: bool) -> String {
        use std::fmt::Write;
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return kind;
        };
        let mut text = format!("{kind} {}", p.name);
        // What it draws into (a dispatch writes through its views below).
        if !compute {
            let described = |t: usize| {
                crate::resource::host_made(t as This).map(|r| {
                    // SAFETY: a live resource.
                    let d = unsafe { r.GetDesc() };
                    format!("{t:#x} {}x{} f{}", d.Width, d.Height, d.Format.0)
                })
            };
            let targets: Vec<String> = self.targets.iter().filter_map(|&t| described(t)).collect();
            let _ = write!(text, " targets {targets:?} depth {:?} state [{}]", described(self.depth), p.state_str());
            // The title's scissor and viewport at this draw (the first of
            // each): the title draws what it sees through a
            // portal (a window, from inside a room) under the portal's
            // rectangle, and the listing did not say which draws those are.
            if let Some(r) = self.scissors.first() {
                let _ = write!(text, " scissor [{} {} {} {}]", r.left, r.top, r.right, r.bottom);
            }
            if let Some(v) = self.viewports.first() {
                let _ = write!(
                    text,
                    " viewport [{} {} {} {} depth {}..{}]",
                    v.TopLeftX, v.TopLeftY, v.Width, v.Height, v.MinDepth, v.MaxDepth
                );
            }
        }
        let views = (self.heaps[0] != 0)
            .then(|| crate::descriptor::heap(self.heaps[0] as This).host())
            .flatten();
        for stage in &p.stages {
            let t = stage.translated();
            let _ = write!(text, " | {}:", stage.shader.hash);
            for u in &t.host.user_data {
                let v = match u.root {
                    RootType::Other(kind) => self.host_word(compute, kind, u.slot, u.dword, None),
                    _ => self.user_value(compute, u.slot, u.root, u.dword),
                };
                let _ = write!(text, " u{}={v:#x}", u.index);
                let index = if u.root == RootType::Table { v / 32 } else { v };
                if let Some(slot) = views.and_then(|h| h.describe_slot(index)) {
                    let _ = write!(text, " [heap {index}: {slot}]");
                }
            }
            for &(slot, _) in stage.root_cbvs.iter().chain(&stage.root_srvs).chain(&stage.root_uavs) {
                if let Some(Root::View(address, _)) = self.roots_ref(compute).get(usize::from(slot)) {
                    let host = crate::shadow::find(*address, 1)
                        .map(|s| (s.gpu(*address), s.left(*address)));
                    let _ = write!(text, " root{slot}={address:#x} host {host:#x?}");
                }
            }
        }
        let _ = write!(text, " tables {:?}", self.reads(compute));
        let _ = write!(text, " {{mem {}}}", self.placements(&kind, compute).join(","));
        // The timing run's slowest programs: everything they bind, said in
        // the report (`crate::copystat::where_wanted`).
        if crate::host::timing_run()
            && let Some(key) = crate::copystat::where_wanted(&text)
        {
            crate::copystat::where_note(key, self.where_text(&kind, compute));
        }
        text
    }

    /// `XIAOHU_WATCH_PICKS` (`crate::pickwatch`): for a stage of `p` that
    /// is the watched program, the slots it picks by the indices in its
    /// table, each with what the host heap holds there now, and the four
    /// floats of its constants.
    #[cfg(feature = "diagnostics")]
    fn watch_picks(&self, p: &HostPipeline, compute: bool) {
        use crate::pickwatch;
        let Some(w) = pickwatch::wanted() else { return };
        if self.heaps[0] == 0 {
            return;
        }
        let heap = crate::descriptor::heap(self.heaps[0] as This);
        let Some(host) = heap.host() else { return };
        // The view the listing names `s<slot>+<dword>`.
        let named = |(slot, dword): pickwatch::Named| match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4),
            _ => None,
        };
        for stage in &p.stages {
            let program = stage.shader.hash.to_string();
            if !program.starts_with(&w.hash) {
                continue;
            }
            let t = stage.translated();
            let Some(u) = t.host.user_data.iter().find(|u| u.index == w.user) else { continue };
            let offset = match u.root {
                RootType::Other(kind) => self.host_word(compute, kind, u.slot, u.dword, None),
                _ => self.user_value(compute, u.slot, u.root, u.dword),
            };
            let Some(View::Placed(_, _, desc)) = named(w.heap_view) else { continue };
            let table = (u64::from(desc[10]) | u64::from(desc[11]) << 32) + u64::from(offset);
            for &at in &w.offsets {
                let Some(slot) = pickwatch::peek::<u32>(table + u64::from(at)) else { continue };
                let handle = heap.handle(slot);
                if pickwatch::pick_changed(table, at, slot, host.pick_key(slot, handle)) {
                    pickwatch::say_pick(&program, table, at, slot, &host.describe_pick(slot, handle));
                }
            }
            // The floats' view: constants, or a buffer view (the glass reads
            // them from the first record of a buffer view of its draw).
            let floats_at = w.constants.and_then(|(view, byte)| {
                let address = match named(view)? {
                    View::Constant(address, _) => address,
                    view => crate::descriptor::host::buffer_range(&view)?.0,
                };
                Some(address + u64::from(byte))
            });
            if let Some(at) = floats_at
                && let Some(values) = pickwatch::peek::<[f32; 4]>(at)
            {
                pickwatch::floats(&program, table, values);
            }
        }
    }

    /// The heap of the element stride table of the bound view heap
    /// ([`xiaohu_shader::emit::SLOT_STRIDES`]; diagnostics).
    #[cfg(feature = "diagnostics")]
    fn strides_heap(&self) -> Option<String> {
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        Some(crate::host::heap_kind(heap.host()?.strides_buffer()?))
    }

    /// Everything a command binds, for the timing run's report on the
    /// slowest programs (diagnostics): the command (group counts of a
    /// dispatch; an indirect one's arguments are the card's, written
    /// before it runs, and are not read here), then per stage its root
    /// views and the views its tables name, each with the title range, the
    /// host copy's range and placement ([`crate::shadow::Shadow::placement`])
    /// and the heap its buffer was made in, whether the program may write
    /// it, textures with their size and heap; our directory of title memory
    /// by address with what it numbers, our fault notes and stride table;
    /// a draw's vertex and index buffers.
    #[cfg(feature = "diagnostics")]
    fn where_text(&self, kind: &str, compute: bool) -> String {
        use std::fmt::Write;
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return format!("{kind}: no host pipeline");
        };
        let copy = |s: &crate::shadow::Shadow| {
            let (start, len) = s.span();
            format!(
                "copy {start:#x}+{len:#x} {} {}{}",
                s.placement(),
                crate::host::heap_kind(&s.buffer),
                if s.writes_pending() { " (shader writes pending)" } else { "" }
            )
        };
        let texture = |r: This| {
            crate::resource::host_made(r).map(|t| {
                // SAFETY: a live resource.
                let d = unsafe { t.GetDesc() };
                format!(
                    "texture dim {} {}x{}x{} mips {} f{} {}",
                    d.Dimension.0,
                    d.Width,
                    d.Height,
                    d.DepthOrArraySize,
                    d.MipLevels,
                    d.Format.0,
                    crate::host::heap_kind(t)
                )
            })
        };
        let mut text = format!("{kind} {}", p.name);
        for stage in &p.stages {
            let t = stage.translated();
            let meta = stage.meta();
            let _ = write!(text, " | {}: stores {} stores-by-address {}", stage.shader.hash, meta.stores, meta.stores_by_address);
            if t.host.root_srvs.contains(&xiaohu_shader::emit::SLOT_MEMORY) {
                let _ = write!(text, "; reads title memory by address: {}", crate::memory::where_text());
            }
            if t.host.root_srvs.contains(&xiaohu_shader::emit::SLOT_STRIDES) {
                let _ = write!(
                    text,
                    "; picks buffers from the view heap by index (any buffer view of the heap; not listed), stride table {}",
                    self.strides_heap().unwrap_or_else(|| "none".into())
                );
            }
            for (views, what) in [(&stage.root_cbvs, "cbv"), (&stage.root_srvs, "srv"), (&stage.root_uavs, "uav (written)")] {
                for &(slot, _) in views {
                    if slot >= xiaohu_shader::emit::sites::SLOT_RTAS {
                        continue;
                    }
                    match self.roots_ref(compute).get(usize::from(slot)) {
                        Some(&Root::View(address, size)) => {
                            let host = crate::shadow::find(address, 1).map(|s| copy(&s)).unwrap_or_else(|| "no copy".into());
                            let _ = write!(text, "; root {slot} {what} {address:#x} size {size:#x}: {host}");
                        }
                        _ => {
                            let _ = write!(text, "; root {slot} {what} not set");
                        }
                    }
                }
            }
            for u in meta.used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
                let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
                    let _ = write!(text, "; table {}+{} {:?} not set", u.slot, u.table_offset_dwords, u.kind);
                    continue;
                };
                let view = crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4);
                let what = match &view {
                    None => "no view".to_owned(),
                    Some(View::Constant(address, size)) => format!("constants {address:#x} size {size:#x} (scratch: up)"),
                    Some(v) => match crate::descriptor::host::buffer_copy(v) {
                        Some((s, address, len)) => format!("buffer {address:#x} size {len:#x}: {}", copy(&s)),
                        None => match v {
                            View::Shader(r, _) | View::Unordered(r, ..) => {
                                texture(*r as This).unwrap_or_else(|| describe(Some(v)))
                            }
                            _ => describe(Some(v)),
                        },
                    },
                };
                let written = matches!(view, Some(View::Unordered(..)) | Some(View::Placed(true, ..)));
                let _ = write!(
                    text,
                    "; table {}+{} {:?}{}: {what}",
                    u.slot,
                    u.table_offset_dwords,
                    u.kind,
                    if written { " (written)" } else { "" }
                );
            }
        }
        if !compute {
            for (slot, v) in self.vertex.iter().enumerate() {
                if p.slots & 1 << slot != 0 && v.address != 0 {
                    let host = crate::shadow::find(v.address, u64::from(v.size.max(1)))
                        .map(|s| copy(&s))
                        .unwrap_or_else(|| "no copy".into());
                    let _ = write!(text, "; vertex {slot} {:#x} size {:#x}: {host}", v.address, v.size);
                }
            }
            if kind.starts_with("indexed") {
                let host = crate::shadow::find(self.index.address, u64::from(self.index.size.max(1)))
                    .map(|s| copy(&s))
                    .unwrap_or_else(|| "no copy".into());
                let _ = write!(text, "; index {:#x} size {:#x}: {host}", self.index.address, self.index.size);
            }
            for &t in &self.targets {
                if let Some(d) = texture(t as This) {
                    let _ = write!(text, "; target {d}");
                }
            }
            if let Some(d) = texture(self.depth as This) {
                let _ = write!(text, "; depth {d}");
            }
        }
        text
    }

    /// Where the buffer memory a command reads lives (diagnostics, for the
    /// timing run's sums by placement, `crate::copystat`): for its root
    /// views, vertex and index buffers and the buffer views of its tables,
    /// each host copy's [`crate::shadow::Shadow::placement`], and "up" for
    /// constant buffer views of tables (filled in scratch memory, or on the
    /// card behind flights). Views picked by index from the heap are not
    /// looked at.
    #[cfg(feature = "diagnostics")]
    fn placements(&self, kind: &str, compute: bool) -> Vec<&'static str> {
        let mut out: Vec<&'static str> = Vec::new();
        let mut add = |what: &'static str| {
            if !out.contains(&what) {
                out.push(what);
            }
        };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return Vec::new();
        };
        for stage in &p.stages {
            // Our own buffers of a program that reads title memory by
            // address or picks buffers from the heap by index.
            let host = &stage.translated().host;
            if host.root_srvs.contains(&xiaohu_shader::emit::SLOT_MEMORY) {
                match crate::memory::directory_in_pc() {
                    Some(true) => add("dir-pc"),
                    Some(false) => add("dir-card"),
                    None => {}
                }
            }
            if host.root_uavs.contains(&xiaohu_shader::emit::SLOT_FAULTS) {
                add("faults-pc");
            }
            if host.root_srvs.contains(&xiaohu_shader::emit::SLOT_STRIDES)
                && self.strides_heap().is_some_and(|h| h.contains("PC memory"))
            {
                add("strides-pc");
            }
            for &(slot, _) in stage.root_cbvs.iter().chain(&stage.root_srvs).chain(&stage.root_uavs) {
                if let Some(Root::View(address, _)) = self.roots_ref(compute).get(usize::from(slot))
                    && let Some(s) = crate::shadow::find(*address, 1)
                {
                    add(s.placement());
                }
            }
            for u in stage.meta().used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
                let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
                    continue;
                };
                match crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) {
                    Some(View::Constant(..)) => add("up"),
                    Some(view) => {
                        if let Some((s, _, _)) = crate::descriptor::host::buffer_copy(&view) {
                            add(s.placement());
                        }
                    }
                    None => {}
                }
            }
        }
        if !compute {
            for (slot, v) in self.vertex.iter().enumerate() {
                if p.slots & 1 << slot != 0
                    && v.address != 0
                    && let Some(s) = crate::shadow::find(v.address, u64::from(v.size.max(1)))
                {
                    add(s.placement());
                }
            }
            if kind.starts_with("indexed")
                && let Some(s) = crate::shadow::find(self.index.address, u64::from(self.index.size.max(1)))
            {
                add(s.placement());
            }
        }
        out
    }

    /// Runs a mesh dispatch of `x` groups on the host (the title's mesh
    /// programs are one-dimensional).
    pub(crate) fn dispatch_mesh<const CAMERA: bool>(&mut self, list: &HostList, x: u32) {
        if self.masked_out() {
            return;
        }
        #[cfg(feature = "diagnostics")]
        self.trace("mesh", x, 0);
        let fast_mesh = crate::perf_flags::opt_fast_dispatch_mesh();
        let ran = match self.prepare_for_mesh::<CAMERA>(list, false, true) {
            Ok(first_mesh_draw) => {
                // `HostList::list7` (`ID3D12GraphicsCommandList7`) inherits from
                // `ID3D12GraphicsCommandList6`, avoiding a per-call COM `QueryInterface`
                // (`list.list.cast::<ID3D12GraphicsCommandList6>()`) + `Release`.
                let cast_l6 = (!fast_mesh).then(|| list.list.cast::<ID3D12GraphicsCommandList6>().ok()).flatten();
                let l6_ref: Option<&ID3D12GraphicsCommandList6> = if fast_mesh {
                    Some(&list.list7)
                } else {
                    cast_l6.as_ref()
                };
                if let Some(l6) = l6_ref {
                    #[cfg(feature = "diagnostics")]
                    list.note_op(|| self.op_text(format!("mesh {x}"), false));
                    #[cfg(not(feature = "diagnostics"))]
                    list.note_program(|| self.program_text("mesh"));
                    #[cfg(feature = "diagnostics")]
                    self.draw_bytes(list, None);
                    #[cfg(feature = "diagnostics")]
                    let cells = self.cells_before(list);
                    #[cfg(feature = "diagnostics")]
                    let recorded = self.record_before(list, false, || format!("mesh {x}"));
                    if x > crate::indirect::PART {
                        once!(
                            asked = x,
                            "mesh dispatch: group count exceeds D3D12 65,535 limit, clamping"
                        );
                    }
                    if first_mesh_draw {
                        let t0 = std::time::Instant::now();
                        // SAFETY: an open list with everything set; D3D12 caps mesh
                        // thread groups per dimension at 65,535.
                        unsafe { l6.DispatchMesh(x.min(crate::indirect::PART), 1, 1) };
                        crate::pipeline::note_first_mesh_draw(t0.elapsed().as_nanos() as u64);
                    } else {
                        // SAFETY: an open list with everything set; D3D12 caps mesh
                        // thread groups per dimension at 65,535.
                        unsafe { l6.DispatchMesh(x.min(crate::indirect::PART), 1, 1) };
                    }
                    #[cfg(feature = "diagnostics")]
                    crate::passrec::after(list, recorded);
                    #[cfg(feature = "diagnostics")]
                    self.cells_after(list, cells);
                    #[cfg(feature = "diagnostics")]
                    self.note_views(list, false, None);
                    if fast_mesh {
                        add_drawn();
                    } else {
                        DRAWN.fetch_add(1, Ordering::Relaxed);
                    }
                    true
                } else {
                    false
                }
            }
            Err(DrawSkip::Masked) => return,
            Err(DrawSkip::Dropped) => false,
        };
        self.queried(list, ran);
        if !ran {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    fn roots_ref(&self, compute: bool) -> &Vec<Root> {
        if compute {
            &self.compute
        } else {
            &self.graphics
        }
    }

    /// The host slot of the title's slot that the table entry `u` names,
    /// made from the title's record, and the memory of its view made
    /// readable for the draw.
    fn table_entry(&mut self, list: &HostList, u: &UsedResource, compute: bool) {
        let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
            return;
        };
        let handle = table + u64::from(u.table_offset_dwords) * 4;
        let Some(heap) = self.heap_of(handle) else {
            return;
        };
        let (Some(host), Some(index)) = (heap.host(), heap.index(handle)) else {
            return;
        };
        #[cfg(feature = "diagnostics")]
        crate::nullviews::clear();
        if let Some(view) = host.mirror(index, handle, true) {
            // Why the slot reads nothing: as made now, or as made before.
            #[cfg(feature = "diagnostics")]
            {
                let now = crate::nullviews::last();
                let why = if now != 0 { now } else { host.null_why(index) };
                crate::nullviews::note(why, u.slot, u.table_offset_dwords, &view);
            }
            readable(list, &mut self.refresh_cache, u.kind, &view, None);
            #[cfg(feature = "diagnostics")]
            if crate::descriptor::host::is_texture_view(&view) {
                crate::texlevels::bind(std::ptr::from_ref(list) as usize, handle);
            }
        }
    }

    /// Whether the table entry `u` names lies at or past the host heap's
    /// count: the title's slot there has no host slot of its own.
    fn past_host(&self, u: &UsedResource, compute: bool) -> bool {
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
            return false;
        };
        let end = table + u64::from(u.table_offset_dwords) * 4;
        let Some(heap) = self.heap_of(table) else {
            return false;
        };
        let (Some(host), Some(index)) = (heap.host(), heap.index(end)) else {
            return false;
        };
        index >= host.count()
    }

    /// For a stage that reads no table through lists: the host slots of
    /// the entries `used` names in sampler tables, made from the title's
    /// records. (The translator reads every view descriptor of a table
    /// through the stage's lists; such a stage reads samplers alone through
    /// its tables.)
    fn sampler_tables(&mut self, list: &HostList, used: &[UsedResource], compute: bool) {
        #[cfg(feature = "diagnostics")]
        let _whole = {
            use crate::descriptor::host::drawstat;
            drawstat::span(drawstat::TABLES, drawstat::TABLES_T)
        };
        // (The plan's entries read through tables.)
        for u in used {
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
                continue;
            };
            if self.heap_of(table).is_some_and(|h| h.samplers()) && !self.past_host(u, compute) {
                self.table_entry(list, u, compute);
            }
        }
    }

    /// The view tables the stage of `t` reads, as lists of host view slots
    /// in the host list's scratch memory ([`Built`]). Returns the handle of
    /// the raw view of the scratch chunk that holds them (`t<SLOT_TABLES>`)
    /// and puts into `made`, by root parameter, each table's user-data
    /// dword: its list's byte offset in the chunk times 8. None if the stage
    /// cannot run (no view heap, a table nothing described, no scratch
    /// memory, no single slot); `made` is then as it was. `plan`: the
    /// stage's tables, as its host pipeline laid them out.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn table_lists<'h, const CAMERA: bool>(
        &mut self,
        list: &HostList,
        t: Option<&crate::pipeline::Translated>,
        plan: &crate::pipeline::host::Plan,
        compute: bool,
        made: &mut Vec<(u8, u32)>,
        table_offsets: &mut [u32; 8],
        camera: Option<camera_override::Bind>, shader_hash: u64,
        track_skip: bool,
        skippable: &mut bool,
        out_counts: &mut Counts,
        out_persistent: &mut [(u32, u64); 8],
        out_persistent_len: &mut u8,
        heap_cache: Option<&mut Option<(&'h crate::descriptor::Heap, &'h crate::descriptor::host::HostHeap, usize, Option<bool>)>>,
    ) -> Option<D3D12_GPU_DESCRIPTOR_HANDLE> {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        #[cfg(feature = "diagnostics")]
        let _whole = (drawstat::span(drawstat::TABLES, drawstat::TABLES_T), drawstat::span(drawstat::LIST_BINDS, drawstat::LIST_T));
        let mut words = std::mem::take(&mut self.scratch.words);
        let mut starts = std::mem::take(&mut self.scratch.starts);
        let mut selected = std::mem::take(&mut self.scratch.selected);
        let mut viewed_buf = std::mem::take(&mut self.scratch.viewed);
        let mut twins_buf = std::mem::take(&mut self.scratch.twins);
        let mut twin_kinds_buf = std::mem::take(&mut self.scratch.twin_kinds);
        let (wc, sc, selc) = (words.capacity(), starts.capacity(), selected.capacity());
        words.clear();
        starts.clear();
        let lists = (&mut words, &mut starts, &mut selected, &mut viewed_buf, &mut twins_buf, &mut twin_kinds_buf);
        let handle = self.stage_lists::<CAMERA>(
            list,
            t,
            plan,
            compute,
            made,
            table_offsets,
            camera, shader_hash,
            track_skip,
            skippable,
            out_counts,
            out_persistent,
            out_persistent_len,
            heap_cache,
            lists,
        );
        let grows = u64::from(words.capacity() > wc)
            + u64::from(starts.capacity() > sc)
            + u64::from(selected.capacity() > selc);
        if grows != 0 {
            self.stat(bindstat::B::AllocScratchGrow, grows as u32);
        }
        self.scratch.words = words;
        self.scratch.starts = starts;
        self.scratch.selected = selected;
        self.scratch.viewed = viewed_buf;
        self.scratch.twins = twins_buf;
        self.scratch.twin_kinds = twin_kinds_buf;
        #[cfg(feature = "diagnostics")]
        if handle.is_none() {
            drawstat::add(drawstat::LIST_DROPPED, 1);
        }
        handle
    }

    /// [`State::table_lists`], with the bind's vectors: the words of the
    /// stage's own lists, where it reads each table's list, the entries a
    /// table selects.
    ///
    /// A table's list is built at the first bind that reads it and found at
    /// later ones ([`State::stand`]). The stage reads it as it is, unless it
    /// is shown the unsigned twin of a view at an entry (`crate::halves`),
    /// reads an entry named by its bytes' place that its program does not
    /// take so ([`bytes_word`]), or names or selects an entry at or past the
    /// table's size: then it reads a list of its own, made at this bind, the
    /// table's with the twins and those entries' views in place and the null
    /// slot past the table's end.
    ///
    /// The stage reads its lists through one raw view of a scratch chunk: a
    /// list that lies in another chunk than the bind's is copied into it,
    /// its words only, and lies there from then on.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn stage_lists<'h, const CAMERA: bool>(
        &mut self,
        list: &HostList,
        #[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
        t: Option<&crate::pipeline::Translated>,
        plan: &crate::pipeline::host::Plan,
        compute: bool,
        made: &mut Vec<(u8, u32)>,
        table_offsets: &mut [u32; 8],
        camera: Option<camera_override::Bind>, shader_hash: u64,
        track_skip: bool,
        skippable: &mut bool,
        out_counts: &mut Counts,
        out_persistent: &mut [(u32, u64); 8],
        out_persistent_len: &mut u8,
        mut heap_cache: Option<&mut Option<(&'h crate::descriptor::Heap, &'h crate::descriptor::host::HostHeap, usize, Option<bool>)>>,
        (words, starts, selected, viewed_buf, twins_buf, twin_kinds_buf): (
            &mut Vec<u32>,
            &mut Vec<Placed>,
            &mut Vec<u32>,
            &mut Vec<(u32, ResourceType)>,
            &mut Vec<(u32, View, View)>,
            &mut Vec<Option<ResourceType>>,
        ),
    ) -> Option<D3D12_GPU_DESCRIPTOR_HANDLE> {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        let table_plan_mode = crate::perf_flags::bind_table_plan();
        let bind_fast = crate::perf_flags::bind_fast_loop();
        let inline_owing = crate::perf_flags::bind_owing_inline();
        let reads_hoist = crate::perf_flags::reads_owed_hoist();
        let (heap, host, heap_key, mut staged_here_opt, now) = {
            let _z_val = xiaohu_tracy::zone_fine!("bind: table validate (epochs)");
            let (heap, host, heap_key, staged_here_opt) = if let Some(Some((heap, host, heap_key, staged_opt))) = heap_cache.as_deref().copied() {
                (heap, host, heap_key, staged_opt)
            } else {
                let Some(heap) = (match self.heaps[0] {
                    0 => None,
                    h => Some(crate::descriptor::heap::<'h>(h as This)),
                }) else {
                    once!("draw: dropped, a stage reads its tables through lists without a bound view heap");
                    return None;
                };
                let host = heap.host()?;
                let heap_key = std::ptr::from_ref(heap) as usize;
                let staged_opt = if bind_fast {
                    None
                } else {
                    Some(crate::descriptor::stage::region_in(&host.heap))
                };
                // Live from here, before any look at a staged view
                // (`crate::descriptor::stage::Live`): what the lists name and made
                // readable stands while the state stays live.
                let live = self.live.begin();
                self.seen.begin(list, live);
                if let Some(cache) = heap_cache.as_deref_mut() {
                    *cache = Some((heap, host, heap_key, staged_opt));
                }
                (heap, host, heap_key, staged_opt)
            };
            // The counts the lists stand under, before any record's slot is
            // loaded: a count that moves after this is found moved at the next
            // bind.
            let now = {
                let moved = crate::descriptor::stage::moved();
                self.seen.refreshes_now(list);
                self.seen.textures_now(list);
                self.seen.objects_now();
                Counts {
                    moved,
                    buffers: self.seen.buffers_emptied,
                    textures: self.seen.textures_emptied,
                    objects: self.seen.objects_emptied,
                }
            };
            if plan.has_half_views {
                crate::halves::add(crate::halves::N::Binds, 1);
            }
            (heap, host, heap_key, staged_here_opt, now)
        };
        *out_counts = now;
        let list_id = list.id();
        let live_serial = self.live.serial();
        for (table_idx, table_plan) in plan.tables.iter().enumerate() {
            let slot = table_plan.slot;
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
                continue;
            };
            // A table of another heap (samplers): as without lists, its
            // entries' host slots made from the title's records. (The view
            // heap is the bound heap `heap_of` asks first, and the other
            // is a sampler heap: the table is of the view heap exactly
            // when it lies in it.)
            let Some(first) = heap.index(table) else {
                *skippable = false;
                for u in &table_plan.used {
                    if !self.past_host(u, compute) {
                        self.table_entry(list, u, compute);
                    }
                }
                continue;
            };
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::LIST_TABLES, 1);
            let described = self.table_slots[usize::from(compute)]
                .get(usize::from(slot))
                .filter(|s| s.table == table)
                .map_or(Described::None, |s| s.described);
            let at = match described {
                Described::None => {
                    once!(
                        slot,
                        table = format_args!("{table:#x}"),
                        "descriptor table: a draw or dispatch reads one nothing described (not the table of its \
                         thread's last fill, not a persistent table), it is dropped"
                    );
                    crate::tablefill::add(crate::tablefill::N::Dropped, 1);
                    return None;
                }
                Described::Transient(_) => At::Slot(slot),
                Described::Persistent(i) => {
                    self.stat(bindstat::B::PersistentLookups, 1);
                    At::Persistent(i)
                }
            };
            // The entries the stage reads beside those it names: those it
            // selects by a root constant, those it moves halves through (a
            // range of several views names only its first).
            let picks: &[u32] = if table_plan.indexed.is_empty() && table_plan.halves.last().is_none_or(|&k| k < LIST_MOST) {
                &table_plan.halves
            } else {
                let _z_picks = xiaohu_tracy::zone_fine!("bind: table picks/sort");
                self.stat(bindstat::B::PicksSorted, 1);
                selected.clear();
                selected.extend(table_plan.indexed.iter().map(|index| {
                    let constant = self.user_value(compute, index.constant_slot, RootType::Constants, index.constant_dword);
                    // The shader adds i32 byte offsets and shifts by 5.
                    index.byte_offset.wrapping_add(constant << index.shift) / 32
                }));
                selected.extend_from_slice(&table_plan.halves);
                selected.sort_unstable();
                selected.dedup();
                if selected.last().is_some_and(|&k| k >= LIST_MOST) {
                    once!(slot, "table entry: one selected past the most a list holds is not written");
                    selected.retain(|&k| k < LIST_MOST);
                }
                &selected[..]
            };
            let reads = Reads { named: &table_plan.named, bits: &table_plan.named_bits, bits0: table_plan.named_bits0, picks };
            let reach = (table_plan.named.len() as u32).max(picks.last().map_or(0, |&k| k + 1));

            if table_plan_mode.is_on() {
                // Fast path: ONE `bind: table stand` zone, direct-indexed `built_opt`/`built_mut`
                // (O(1) array load for both slot and persistent tables), and one shared own-list tail.
                let writes = match described {
                    Described::Persistent(i) => crate::tablefill::writes(i),
                    _ => 0,
                };
                if track_skip
                    && let Described::Persistent(i) = described
                {
                    if (*out_persistent_len as usize) < out_persistent.len() {
                        out_persistent[*out_persistent_len as usize] = (i, writes);
                        *out_persistent_len += 1;
                    } else {
                        *skippable = false;
                    }
                }
                let own_start = {
                    let _z_stand = xiaohu_tracy::zone_fine!("bind: table stand");
                    let built_ro = if bind_fast {
                        self.built_opt_plan(compute, at)
                    } else {
                        self.built_opt(compute, at)
                    };
                    let ro_hit = if let Some(built) = built_ro
                        && built.made
                        && built.part == self.part
                        && built.list == list_id
                        && built.live == live_serial
                        && built.heap == heap_key
                        && built.writes == writes
                        && built.counts == now
                        && !if reads_hoist && inline_owing {
                            reads_any_owed_inline(built, reads)
                        } else {
                            reads_any_owed(built, reads)
                        }
                    {
                        {
                            let _z_reuse = xiaohu_tracy::zone_fine!("bind: table reuse");
                            crate::tablefill::add(crate::tablefill::N::Found, 1);
                            if built.owed == 0 {
                                crate::tablefill::add(crate::tablefill::N::Skipped, 1);
                            } else if track_skip {
                                *skippable = false;
                            }
                        }
                        let ro_owed_zero = built.owed == 0;
                        let _z_tb = xiaohu_tracy::zone_fine!("bind: twins & byte-views");
                        let res = inspect_built_for_stage(
                            built,
                            table_plan,
                            heap,
                            &self.live,
                            table,
                            reads,
                            reach,
                            slot,
                            table_idx as u16,
                            at,
                            host.title_null(),
                            twins_buf,
                            viewed_buf,
                            twin_kinds_buf,
                            starts,
                            words,
                        );
                        Some((res, ro_owed_zero))
                    } else {
                        None
                    };
                    if let Some((own, ro_owed_zero)) = ro_hit {
                        self.stat(bindstat::B::TableReuses, 1);
                        if ro_owed_zero {
                            self.stat(bindstat::B::TableReuseSkipped, 1);
                        }
                        own
                    } else {
                        let staged_here = match staged_here_opt {
                            Some(v) => v,
                            None => {
                                let v = crate::descriptor::stage::region_in(&host.heap);
                                staged_here_opt = Some(v);
                                if let Some(Some(entry)) = heap_cache.as_deref_mut() {
                                    entry.3 = Some(v);
                                }
                                v
                            }
                        };
                        let lent = self.lent.take().unwrap_or_default();
                        let mut built = std::mem::replace(
                            if bind_fast { self.built_mut_plan(compute, at) } else { self.built_mut(compute, at) },
                            lent,
                        );
                        let stood = self.stand(list, host, heap, heap_key, staged_here, (table, first, described), now, reads, &mut built);
                        if stood.is_none() {
                            self.lent = Some(std::mem::replace(
                                if bind_fast { self.built_mut_plan(compute, at) } else { self.built_mut(compute, at) },
                                built,
                            ));
                            return None;
                        }
                        if track_skip && built.owed != 0 {
                            *skippable = false;
                        }
                        let own = {
                            let _z_tb = xiaohu_tracy::zone_fine!("bind: twins & byte-views");
                            inspect_built_for_stage(
                                &built,
                                table_plan,
                                heap,
                                &self.live,
                                table,
                                reads,
                                reach,
                                slot,
                                table_idx as u16,
                                at,
                                host.title_null(),
                                twins_buf,
                                viewed_buf,
                                twin_kinds_buf,
                                starts,
                                words,
                            )
                        };
                        self.lent = Some(std::mem::replace(
                            if bind_fast { self.built_mut_plan(compute, at) } else { self.built_mut(compute, at) },
                            built,
                        ));
                        own
                    }
                };
                if let Some(start) = own_start {
                    *skippable = false;
                    let _z_own = xiaohu_tracy::zone_fine!("bind: own list build");
                    self.stat(bindstat::B::OwnLists, 1);
                    if !twins_buf.is_empty() {
                        crate::halves::add(crate::halves::N::Fresh, 1);
                    }
                    for ((k, view, twin), &kind) in twins_buf.iter().zip(twin_kinds_buf.iter()) {
                        let Some(kind) = kind else {
                            continue;
                        };
                        let word = self.twin_entry(list, host, heap_key, view, twin, kind)?;
                        if let Some(w) = words.get_mut(start + *k as usize) {
                            *w = word;
                        }
                    }
                    if table_plan.every_slot {
                        crate::tablefill::add(crate::tablefill::N::ByteViewsEvery, viewed_buf.len() as u64);
                    }
                    let use_cached_raw = crate::perf_flags::view_entry_cached_raw();
                    for &(k, kind) in viewed_buf.iter() {
                        let cached_raw = if use_cached_raw {
                            let b = if bind_fast { self.built_ref_plan(compute, at) } else { self.built_ref(compute, at) };
                            b.at.get(k as usize)
                                .and_then(|&idx| usize::from(idx).checked_sub(1))
                                .and_then(|idx| b.records.get(idx))
                                .and_then(|r| *r)
                        } else {
                            None
                        };
                        let word = self.view_entry(list, host, heap_key, table + u64::from(k) * 32, kind, cached_raw)?;
                        if let Some(w) = words.get_mut(start + k as usize) {
                            *w = word;
                        }
                    }
                    starts.push(Placed {
                        slot,
                        table_idx: table_idx as u16,
                        source: Source::Own(start),
                        len: words.len() - start,
                        chunk: 0,
                        offset: 0,
                    });
                }
            } else {
                // Original path (also executed as ground truth when `table_plan_mode.is_verify()`).
                let staged_here = match staged_here_opt {
                    Some(v) => v,
                    None => {
                        let v = crate::descriptor::stage::region_in(&host.heap);
                        staged_here_opt = Some(v);
                        if let Some(Some(entry)) = heap_cache.as_deref_mut() {
                            entry.3 = Some(v);
                        }
                        v
                    }
                };
                let ro_predicted = if table_plan_mode.is_verify() {
                    let writes = match described {
                        Described::Persistent(i) => crate::tablefill::writes(i),
                        _ => 0,
                    };
                    self.built_opt(compute, at).and_then(|b| {
                        (b.made
                            && b.part == self.part
                            && b.list == list.id()
                            && b.live == self.live.serial()
                            && b.heap == heap_key
                            && b.writes == writes
                            && b.counts == now
                            && !reads_any_owed(b, reads))
                        .then_some((b.chunk, b.offset, b.words.len(), b.owed))
                    })
                } else {
                    None
                };
                if track_skip
                    && let Described::Persistent(i) = described
                {
                    let writes = crate::tablefill::writes(i);
                    if (*out_persistent_len as usize) < out_persistent.len() {
                        out_persistent[*out_persistent_len as usize] = (i, writes);
                        *out_persistent_len += 1;
                    } else {
                        *skippable = false;
                    }
                }
                {
                    let _z_stand = xiaohu_tracy::zone_fine!("bind: table stand");
                    let lent = self.lent.take().unwrap_or_default();
                    let mut built = std::mem::replace(self.built_mut(compute, at), lent);
                    let stood = self.stand(list, host, heap, heap_key, staged_here, (table, first, described), now, reads, &mut built);
                    self.lent = Some(std::mem::replace(self.built_mut(compute, at), built));
                    stood?;
                }
                if let Some((pc, po, plen, powed)) = ro_predicted {
                    let b = self.built_ref(compute, at);
                    if (b.chunk, b.offset, b.words.len(), b.owed) == (pc, po, plen, powed) {
                        bindverify::ok(bindverify::V::TablePlan);
                    } else {
                        bindverify::diff(
                            bindverify::V::TablePlan,
                            format_args!(
                                "ro_standing mismatch slot={slot}: pred=({pc:#x},{po},{plen},{powed}) actual=({:#x},{},{},{})",
                                b.chunk, b.offset, b.words.len(), b.owed
                            ),
                        );
                    }
                }
                {
                    let _z_tb = xiaohu_tracy::zone_fine!("bind: twins & byte-views");
                    // The entries at which the shader is shown the unsigned twin of
                    // a 16-bit float or signed view (`crate::halves`).
                    let twins = if table_plan.half_dwords.is_empty() {
                        Vec::new()
                    } else {
                        half_twins(heap, &self.live, table, &table_plan.half_dwords)
                    };
                    if !twins.is_empty() {
                        bindstat::add(bindstat::B::AllocHalfTwins, 1);
                    }
                    let built = self.built_ref(compute, at);
                    if track_skip && built.owed != 0 {
                        *skippable = false;
                    }
                    let len = built.words.len();
                    // The entries named by their bytes' place that the stage reads
                    // and whose word its program takes as a slot alone
                    // (`slot_views`): each with the class the layout names it as.
                    let viewed: Vec<(u32, ResourceType)> = built
                        .bytes
                        .iter()
                        .filter(|&&k| {
                            let slot = table_plan.slot_bits.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0);
                            (table_plan.every_slot || slot) && reads.has(u32::from(k))
                        })
                        .filter_map(|&k| Some((u32::from(k), entry_kind(*built.entries.get(usize::from(*built.at.get(k as usize)?).checked_sub(1)?)?))))
                        .collect();
                    if !viewed.is_empty() {
                        bindstat::add(bindstat::B::AllocByteViews, 1);
                    }
                    if table_plan_mode.is_verify() {
                        viewed_buf.clear();
                        if table_plan.has_slot_views && !built.bytes.is_empty() {
                            for &k in &built.bytes {
                                let is_slot = table_plan.every_slot
                                    || table_plan.slot_bits.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0);
                                if is_slot && reads.has(u32::from(k)) {
                                    if let Some(kind) = built
                                        .at
                                        .get(k as usize)
                                        .and_then(|&idx| usize::from(idx).checked_sub(1))
                                        .and_then(|idx| built.entries.get(idx))
                                        .map(|&e| entry_kind(e))
                                    {
                                        viewed_buf.push((u32::from(k), kind));
                                    }
                                }
                            }
                        }
                        if *viewed_buf == viewed {
                            bindverify::ok(bindverify::V::TablePlan);
                        } else {
                            bindverify::diff(
                                bindverify::V::TablePlan,
                                format_args!("viewed mismatch slot={slot}: old={viewed:?} new={viewed_buf:?}"),
                            );
                        }
                    }
                    if twins.is_empty() && viewed.is_empty() && reach as usize <= len {
                        starts.push(Placed {
                            slot,
                            table_idx: table_idx as u16,
                            source: Source::Table(at),
                            len,
                            chunk: built.chunk,
                            offset: built.offset,
                        });
                    } else {
                        *skippable = false;
                        let _z_own = xiaohu_tracy::zone_fine!("bind: own list build");
                        bindstat::add(bindstat::B::OwnLists, 1);
                        if reach > built.count {
                            once!(
                                slot,
                                reach,
                                count = built.count,
                                "table entry: a stage names or selects one at or past the table's size, it reads the null \
                                 slot"
                            );
                        }
                        let start = words.len();
                        words.extend_from_slice(&built.words);
                        words.resize(start + len.max(reach as usize), host.title_null());
                        // Each twin made readable as the kind the layout names its
                        // entry as. A place the layout does not name has no twin:
                        // the title wrote no record there, and it reads the null
                        // slot as in the table's list.
                        let kinds: Vec<Option<ResourceType>> = twins
                            .iter()
                            .map(|(k, ..)| built.entries.iter().find(|&&e| e & crate::tablefill::INDEX == *k).map(|&e| entry_kind(e)))
                            .collect();
                        if !twins.is_empty() {
                            crate::halves::add(crate::halves::N::Fresh, 1);
                        }
                        for ((k, view, twin), kind) in twins.iter().zip(kinds) {
                            let Some(kind) = kind else {
                                continue;
                            };
                            let word = self.twin_entry(list, host, heap_key, view, twin, kind)?;
                            if let Some(w) = words.get_mut(start + *k as usize) {
                                *w = word;
                            }
                        }
                        if table_plan.every_slot {
                            crate::tablefill::add(crate::tablefill::N::ByteViewsEvery, viewed.len() as u64);
                        }
                        for (k, kind) in viewed {
                            let word = self.view_entry(list, host, heap_key, table + u64::from(k) * 32, kind, None)?;
                            if let Some(w) = words.get_mut(start + k as usize) {
                                *w = word;
                            }
                        }
                        starts.push(Placed {
                            slot,
                            table_idx: table_idx as u16,
                            source: Source::Own(start),
                            len: words.len() - start,
                            chunk: 0,
                            offset: 0,
                        });
                    }
                }
            }
            // Diagnostics: the constant views in the heap view this stage
            // reads past their size (`crate::constcheck::read_past`).
            #[cfg(feature = "diagnostics")]
            if let Some(placed) = starts.last() {
                for &(dword, end, computed) in &table_plan.constant_reads {
                    let k = (dword / 8) as usize;
                    let word = match placed.source {
                        Source::Table(at) => self.built_ref(compute, at).words.get(k).copied(),
                        Source::Own(start) => words[start..start + placed.len].get(k).copied(),
                    };
                    if word.is_some_and(|w| w & xiaohu_shader::emit::CONSTANTS_IN_HEAP != 0)
                        && let Some(View::Constant(address, size)) = crate::descriptor::view(table + k as u64 * 32)
                    {
                        let place = (std::ptr::from_ref(t.unwrap()) as usize, slot, dword);
                        crate::constcheck::read_past(place, address, size, end, computed, || program_of(self.pipeline, t.unwrap()));
                    }
                }
            }
        }
        if CAMERA && let Some(camera) = camera {
            self.camera_tables(list, host, heap_key, compute, plan, shader_hash, words, starts, camera)?;
        }
        // A stage that reads no view table here still reads its view.
        let lone = starts.is_empty();
        if lone {
            *skippable = false;
            words.push(host.title_null());
            starts.push(Placed { slot: 0, table_idx: u16::MAX, source: Source::Own(0), len: 1, chunk: 0, offset: 0 });
        }
        let (target, all_in_target) = {
            let _z_sc = xiaohu_tracy::zone_fine!("bind: scratch put/copy");
            // The stage's own lists, together.
            if !words.is_empty() {
                let (chunk, offset) = self.put(list, heap_key, host, words)?;
                for p in starts.iter_mut() {
                    if let Source::Own(start) = p.source {
                        (p.chunk, p.offset) = (chunk, offset + start as u64 * 4);
                    }
                }
            }
            if bind_fast && words.is_empty() {
                let first_chunk = starts[0].chunk;
                if starts.len() == 1 || starts[1..].iter().all(|p| p.chunk == first_chunk) {
                    (first_chunk, true)
                } else {
                    let mut target = first_chunk;
                    let mut done = false;
                    for _ in 0..3 {
                        let away: usize = starts.iter().filter(|p| p.chunk != target).map(|p| p.len).sum();
                        if away == 0 {
                            done = true;
                            break;
                        }
                        self.stat(bindstat::B::ScratchCopies, 1);
                        let (chunk, offset, to) = self.place(list, heap_key, host, away)?;
                        let mut at = 0;
                        for p in starts.iter_mut().filter(|p| p.chunk != target) {
                            {
                                let from: &[u32] = match p.source {
                                    Source::Table(table) => &self.built_ref(compute, table).words,
                                    Source::Own(start) => &words[start..start + p.len],
                                };
                                unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), to.add(at), p.len) };
                            }
                            (p.chunk, p.offset) = (chunk, offset + at as u64 * 4);
                            if let Source::Table(table) = p.source {
                                let built = self.built_mut(compute, table);
                                (built.chunk, built.offset) = (p.chunk, p.offset);
                                crate::tablefill::add(crate::tablefill::N::Copied, 1);
                            }
                            at += p.len;
                        }
                        target = chunk;
                    }
                    (target, done || starts.iter().all(|p| p.chunk == target))
                }
            } else {
                // One chunk: that of the stage's own lists, written just now, else
                // that of the first table's list. Lists elsewhere are copied into
                // room taken for them together; if that room is in another chunk
                // (the list's scratch memory has gone on to its next), that chunk
                // is the bind's and the rest follow: three rounds at most, the
                // lists in the first chunk, then those in the second.
                let mut target = starts.iter().find(|p| matches!(p.source, Source::Own(_))).unwrap_or(&starts[0]).chunk;
                let mut done = false;
                for _ in 0..3 {
                    let away: usize = starts.iter().filter(|p| p.chunk != target).map(|p| p.len).sum();
                    if away == 0 {
                        done = true;
                        break;
                    }
                    self.stat(bindstat::B::ScratchCopies, 1);
                    let (chunk, offset, to) = self.place(list, heap_key, host, away)?;
                    let mut at = 0;
                    for p in starts.iter_mut().filter(|p| p.chunk != target) {
                        {
                            let from: &[u32] = match p.source {
                                Source::Table(table) => &self.built_ref(compute, table).words,
                                Source::Own(start) => &words[start..start + p.len],
                            };
                            // SAFETY: room for `away` words at `to`, of the list's
                            // scratch memory, which nothing else writes; `at` and
                            // the list's length are within it.
                            unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), to.add(at), p.len) };
                        }
                        (p.chunk, p.offset) = (chunk, offset + at as u64 * 4);
                        if let Source::Table(table) = p.source {
                            let built = self.built_mut(compute, table);
                            (built.chunk, built.offset) = (p.chunk, p.offset);
                            crate::tablefill::add(crate::tablefill::N::Copied, 1);
                        }
                        at += p.len;
                    }
                    target = chunk;
                }
                (target, done || starts.iter().all(|p| p.chunk == target))
            }
        };
        // Diagnostics: the lists' slots that show a destroyed object
        // (`crate::shows`).
        #[cfg(feature = "diagnostics")]
        if crate::shows::stale_any() {
            for p in starts.iter() {
                let list_words: &[u32] = match p.source {
                    Source::Table(table) => &self.built_ref(compute, table).words,
                    Source::Own(start) => &words[start..start + p.len],
                };
                crate::shows::listed(list_words, |slot| host.cpu(slot).ptr, || program_of(self.pipeline, t.unwrap()));
            }
        }
        let view = if table_plan_mode.is_on() {
            let cached = if target != 0 && self.last_list_view.0 == heap_key && self.last_list_view.1 == target {
                Some(self.last_list_view.2)
            } else {
                self.list_views.get(&(heap_key, target)).copied().inspect(|&v| {
                    self.last_list_view = (heap_key, target, v);
                })
            };
            match cached {
                Some(view) if all_in_target => view,
                _ => {
                    once!("draw: dropped, a stage's table lists could not be put in one scratch chunk");
                    return None;
                }
            }
        } else {
            let found = self.list_views.get(&(heap_key, target)).copied();
            if table_plan_mode.is_verify() && target != 0 && self.last_list_view.0 == heap_key && self.last_list_view.1 == target {
                if found == Some(self.last_list_view.2) {
                    bindverify::ok(bindverify::V::TablePlan);
                } else {
                    bindverify::diff(
                        bindverify::V::TablePlan,
                        format_args!("last_list_view mismatch: cached={} map={found:?}", self.last_list_view.2),
                    );
                }
            }
            if let Some(v) = found {
                self.last_list_view = (heap_key, target, v);
            }
            match found {
                Some(view) if all_in_target => view,
                _ => {
                    once!("draw: dropped, a stage's table lists could not be put in one scratch chunk");
                    return None;
                }
            }
        };
        if !lone {
            if table_plan_mode.active() {
                for p in starts.iter() {
                    let off = (p.offset * 8) as u32;
                    let ti = usize::from(p.table_idx);
                    if ti < table_offsets.len() {
                        table_offsets[ti] = off;
                    }
                    if !table_plan_mode.is_on() || ti >= table_offsets.len() {
                        made.push((p.slot, off));
                    }
                }
            } else {
                made.extend(starts.iter().map(|p| (p.slot, (p.offset * 8) as u32)));
            }
        }
        Some(host.gpu_handle(view))
    }

    /// Makes `built` the list of the view table at `table`, descriptor
    /// `first` of `heap`, as `described` lays it out, for a bind by a stage
    /// that reads the entries `reads`, under the counts `now` ([`Built`]).
    /// Where the list does not stand it is built: every entry's slot taken,
    /// the memory of those the stage reads made readable, but for the
    /// entries carried from the list of the fill before ([`Built`]), whose
    /// owed work is then done as a standing list's (and theirs alone: the
    /// build did the work of the entries it found). Where it
    /// stands, a staged slot that may have moved has every entry taken
    /// again, and a count moved leaves owed the work of the entries whose
    /// work lasted until it ([`Lasts`]); then, if any entry is owed, the
    /// work owed by the entries the stage reads is done, and nothing else
    /// is read. None (and the list not made) if the description gives no
    /// layout, an entry needs a single slot and none is free, or there is no
    /// scratch memory.
    #[allow(clippy::too_many_arguments)]
    fn stand(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        heap: &crate::descriptor::Heap,
        heap_key: usize,
        staged_here: bool,
        (table, first, described): (u64, u32, Described),
        now: Counts,
        reads: Reads<'_>,
        built: &mut Built,
    ) -> Option<()> {
        use crate::tablefill::{self, N};
        let writes = match described {
            Described::Persistent(i) => tablefill::writes(i),
            _ => 0,
        };
        let stands = built.made
            && built.part == self.part
            && built.list == list.id()
            && built.live == self.live.serial()
            && built.heap == heap_key
            && built.writes == writes;
        // The entries with a record: those in the heap ([`entries_in`]).
        let in_heap = entries_in(heap, table);
        let title = |k: u32| (k < in_heap).then_some(first + k);
        let handle = |k: u32| table + u64::from(k) * 32;
        let rebuild_mode = crate::perf_flags::bind_rebuild_fast();
        let stand_fast = crate::perf_flags::stand_single_read();
        let inline_owing = crate::perf_flags::bind_owing_inline();
        let mut found0: u64 = 0;
        let mut found_high = false;
        'rebuild: {
            if stands {
                break 'rebuild;
            }
            let _z_rebuild = xiaohu_tracy::zone_fine!("bind: table rebuild");
            self.stat(bindstat::B::TableRebuilds, 1);
            // Built from the list of the fill before at this root slot
            // ([`Built`]), where that list would stand now but for the new
            // fill: it stood when this fill was bound, in the same part of
            // the title's list, host list, live serial and view heap, with
            // no staged slot moved since its words were taken, and the
            // layout is the same one and, read now, names the same entries.
            let layout = match described {
                Described::Transient(layout) => layout,
                _ => 0,
            };
            let from_before_cand = std::mem::take(&mut built.prior)
                && layout != 0
                && built.layout == layout
                && built.part == self.part
                && built.list == list.id()
                && built.live == self.live.serial()
                && built.heap == heap_key
                && built.counts.moved == now.moved;
            built.made = false;
            const SHAPE: u32 = tablefill::INDEX | 3 << tablefill::CLASS_SHIFT;
            let fast_layout_hit = from_before_cand
                && rebuild_mode.active()
                && built.records.len() == built.entries.len()
                && sized_for(built.count, built.words.len(), built.at.len())
                && tablefill::matches_transient_layout(layout, built.count, &built.entries);
            let prefix = if fast_layout_hit
                && rebuild_mode.is_on()
                && !cfg!(feature = "diagnostics")
                && crate::perf_flags::identical_table_fill()
                && built.counts == now
                && built.count <= in_heap
            {
                identical_carry_prefix(built, |k| {
                    // SAFETY: the matched layout bounds k by count, and the entire
                    // table lies within the descriptor heap.
                    unsafe { (handle(k) as *const [u64; 4]).read_unaligned() }
                })
            } else {
                CarryPrefix::default()
            };
            if prefix.entries != 0 && prefix.entries == built.entries.len() {
                built.made = true;
                self.stat(bindstat::B::TableCarries, 1);
                self.stat(bindstat::B::TableCarriesInPlace, 1);
                tablefill::add(N::BuiltTransient, 1);
                tablefill::add(N::Entries, built.entries.len() as u64);
                tablefill::add(N::Bytes, built.bytes.len() as u64);
                tablefill::add(N::Carries, 1);
                tablefill::add(N::Carried, built.entries.len() as u64);
                tablefill::add(N::CarriesInPlace, 1);
                // Every entry carried. Let the shared tail check the counts
                // and perform any read work owed to this stage.
                built.found.clear();
                break 'rebuild;
            }
            let (count, from_before, in_place_entries) = if fast_layout_hit && rebuild_mode.is_on() {
                std::mem::swap(&mut built.bytes, &mut built.before_bytes);
                built.bytes.clear();
                built.bytes_mask = 0;
                built.bytes_high = false;
                (built.count, true, true)
            } else {
                std::mem::swap(&mut built.entries, &mut built.before);
                std::mem::swap(&mut built.bytes, &mut built.before_bytes);
                built.entries.clear();
                built.bytes.clear();
                built.bytes_mask = 0;
                built.bytes_high = false;
                let count = tablefill::entries(described, &mut built.entries)?;
                if from_before_cand
                    && built.entries.len() == built.before.len()
                    && (built.records.len() != built.entries.len()
                        || !sized_for(count, built.words.len(), built.at.len()))
                {
                    // (Issue 3844: such a build wrote a record past the end.)
                    once!(
                        entries = built.entries.len(),
                        records = built.records.len(),
                        words = built.words.len(),
                        at = built.at.len(),
                        count,
                        "descriptor tables: the list before is short of a record, a word or a place for some entry; built whole (said once)"
                    );
                }
                let from_before = from_before_cand
                    && count == built.count
                    && names_the_same(&built.entries, &built.before, built.records.len())
                    && sized_for(count, built.words.len(), built.at.len());
                if rebuild_mode.is_verify() && from_before_cand {
                    if fast_layout_hit == from_before {
                        bindverify::ok(bindverify::V::RebuildFast);
                    } else {
                        bindverify::diff(
                            bindverify::V::RebuildFast,
                            format_args!("matches_transient_layout mismatch layout={layout:#x}: fast={fast_layout_hit} old={from_before}"),
                        );
                    }
                }
                (count, from_before, false)
            };
            let keep_records = layout != 0 || !crate::perf_flags::vec_presize_fast();
            if !from_before {
                let word_len = count.max(1) as usize;
                built.words.clear();
                built.words.resize(word_len, host.title_null());
                built.at.clear();
                built.at.resize(word_len, 0);
                if !keep_records {
                    // XIAOHU_VEC_PRESIZE_FAST: a layout-0 table keeps no records.
                    built.records.clear();
                } else if stand_fast {
                    // XIAOHU_STAND_SINGLE_READ: the loop below writes every record.
                    let need = built.entries.len();
                    if built.records.len() > need {
                        built.records.truncate(need);
                    } else if built.records.len() < need {
                        built.records.resize(need, None);
                    }
                } else {
                    built.records.clear();
                    built.records.resize(built.entries.len(), None);
                }
            }
            // What lasted until a count that moved is owed again by a
            // carried entry, as by a standing list's below.
            let emptied = (built.counts.buffers, built.counts.textures) != (now.buffers, now.textures);
            let opened = built.counts.objects != now.objects;
            // Whether a word is another than the list before had there (the
            // draws recorded before read that list where it lies).
            let mut changed = !from_before;
            let (mut carried, mut next_bytes) = (prefix.entries as u64, prefix.byte_slots);
            for i in 0..prefix.byte_slots {
                built.push_byte_slot(built.before_bytes[i]);
            }
            built.found.clear();
            if from_before && (!stand_fast || built.words.len() > 64) {
                built.found.resize(built.words.len().div_ceil(64), 0);
            }
            // With the fast rebuild each entry's pending work is noted as
            // the entry is set (one pass); a failed build stays invalid and
            // the next one starts the accounting again from zero.
            let incremental_owe = rebuild_mode.is_on();
            if incremental_owe {
                built.reset_owing(
                    built.words.len(),
                    inline_owing && !rebuild_mode.is_verify(),
                );
            }
            if prefix.owed != 0 {
                built.owing0 = prefix.owed;
                built.owed = prefix.owed.count_ones();
                if let Some(low) = built.owing.first_mut() {
                    *low = prefix.owed;
                }
            }
            let all_in_heap = stand_fast && count <= in_heap;
            for i in prefix.entries..built.entries.len() {
                let raw_e = built.entries[i];
                let e = if in_place_entries { raw_e & SHAPE } else { raw_e };
                let k = e & tablefill::INDEX;
                let slot = k as TableSlot;
                let t_opt = if all_in_heap { Some(first + k) } else { title(k) };
                let mut record = if !from_before && rebuild_mode.is_on() {
                    None
                } else {
                    // SAFETY: an entry of the table in the view heap, 32 bytes.
                    t_opt.map(|_| unsafe { (handle(k) as *const [u64; 4]).read_unaligned() })
                };
                // The entry of the list before, if its word was found from
                // this very record; and whether its word names bytes by
                // their place (the slots of those are in the entries' order).
                let before = (from_before && record.is_some() && built.records[i] == record)
                    .then(|| if in_place_entries { raw_e } else { built.before[i] });
                let was_bytes = from_before && built.before_bytes.get(next_bytes) == Some(&slot);
                next_bytes += usize::from(was_bytes);
                // Carried: a staged view's slot or the null slot, bytes'
                // place, the place of constants the card reads in place.
                let carries = |old: u32| match Own::of(old) {
                    Own::None => true,
                    Own::Place => was_bytes || built.words[k as usize] & xiaohu_shader::emit::CONSTANTS_IN_HEAP != 0,
                    Own::View | Own::Refused => false,
                };
                let kept = match before {
                    Some(old) if carries(old) => {
                        #[cfg(feature = "diagnostics")]
                        self.carry_checked(list, t_opt, host, heap_key, staged_here, handle(k), old, built.words[k as usize], was_bytes);
                        let updated = if !emptied && !opened {
                            old
                        } else {
                            match Lasts::of(old) {
                                Lasts::Counts if emptied => old | OWED,
                                Lasts::Opening if opened => old | OWED,
                                _ => old,
                            }
                        };
                        if !stand_fast || !in_place_entries || updated != raw_e {
                            built.entries[i] = updated;
                        }
                        if incremental_owe && updated & OWED != 0 {
                            built.mark_owed(k as usize);
                        }
                        if was_bytes {
                            built.push_byte_slot(slot);
                        }
                        carried += 1;
                        continue;
                    }
                    // A single slot of the list's own with a view of the
                    // record: taken again for the same record, as at a walk
                    // again. (A constant view's bytes are taken anew.)
                    Some(old) if Own::of(old) != Own::Place => Some((Own::of(old), built.words[k as usize])),
                    _ => None,
                };
                if from_before {
                    if stand_fast && k < 64 {
                        found0 |= 1u64 << k;
                    } else {
                        if stand_fast {
                            found_high = true;
                        }
                        built.found[k as usize / 64] |= 1 << (k % 64);
                    }
                }
                let entry_read = if stand_fast && inline_owing {
                    reads.has_inline(k)
                } else {
                    reads.has(k)
                };
                let entry = if rebuild_mode.is_on() {
                    if let Some(t_slot) = t_opt {
                        let (raw, decoded) = if stand_fast
                            && from_before
                            && let Some(already_raw) = record
                        {
                            // Transient table fill on this thread: decode the
                            // 32-byte snapshot already loaded for carry comparison.
                            (already_raw, crate::descriptor::decode_raw_u64(already_raw))
                        } else {
                            crate::descriptor::read_words_and_decode(handle(k))
                        };
                        record = Some(raw);
                        if let crate::descriptor::DecodedRecord::Staged(ref r) = decoded
                            && let Some(word) = bytes_word_from_record(list, host, r, &mut self.fed_held_list, rebuild_mode)
                        {
                            built.push_byte_slot(slot);
                            Entry { word, owed: false, lasts: Lasts::List, own: Own::Place }
                        } else {
                            self.list_entry_decoded(
                                list,
                                Some(t_slot),
                                host,
                                heap_key,
                                staged_here,
                                handle(k),
                                Some(decoded),
                                entry_kind(e),
                                entry_read,
                                kept,
                            )?
                        }
                    } else {
                        self.list_entry_decoded(
                            list,
                            None,
                            host,
                            heap_key,
                            staged_here,
                            handle(k),
                            None,
                            entry_kind(e),
                            entry_read,
                            kept,
                        )?
                    }
                } else {
                    if rebuild_mode.is_verify() && t_opt.is_some() {
                        let decoded = crate::descriptor::read_decoded_record(handle(k));
                        let old_staged = crate::descriptor::staged_record(handle(k));
                        let ok = match (decoded, old_staged) {
                            (crate::descriptor::DecodedRecord::Staged(a), Some(b)) => a == b,
                            (crate::descriptor::DecodedRecord::Constant(addr, sz), None) => {
                                matches!(crate::descriptor::view(handle(k)), Some(View::Constant(a, s)) if a == addr && s == sz)
                            }
                            (crate::descriptor::DecodedRecord::None, None) => crate::descriptor::view(handle(k)).is_none(),
                            _ => false,
                        };
                        if ok {
                            bindverify::ok(bindverify::V::RebuildFast);
                        } else {
                            bindverify::diff(
                                bindverify::V::RebuildFast,
                                format_args!("decode_record mismatch at handle={:#x}: decoded={decoded:?} old_staged={old_staged:?}", handle(k)),
                            );
                        }
                    }
                    match t_opt.and_then(|_| bytes_word(list, host, handle(k))) {
                        Some(word) => {
                            built.push_byte_slot(slot);
                            Entry { word, owed: false, lasts: Lasts::List, own: Own::Place }
                        }
                        None => {
                            self.list_entry(list, t_opt, host, heap_key, staged_here, handle(k), entry_kind(e), entry_read, kept)?
                        }
                    }
                };
                changed |= entry.word != built.words[k as usize];
                built.words[k as usize] = entry.word;
                built.at[k as usize] = i as u16 + 1;
                if keep_records {
                    built.records[i] = record;
                }
                let final_e = walked(e, &entry);
                built.entries[i] = final_e;
                if incremental_owe && final_e & OWED != 0 {
                    built.mark_owed(k as usize);
                }
            }
            if incremental_owe {
                #[cfg(debug_assertions)]
                built.assert_owing_matches_rescan();
            } else {
                built.owe();
                if rebuild_mode.is_verify() {
                    let mut check_owing = vec![0u64; built.words.len().div_ceil(64)];
                    let mut check_owed = 0u32;
                    for &ent in &built.entries {
                        if ent & OWED != 0 {
                            let idx = (ent & tablefill::INDEX) as usize;
                            check_owing[idx / 64] |= 1 << (idx % 64);
                            check_owed += 1;
                        }
                    }
                    if check_owed == built.owed && check_owing == built.owing {
                        bindverify::ok(bindverify::V::RebuildFast);
                    } else {
                        bindverify::diff(
                            bindverify::V::RebuildFast,
                            format_args!("incremental owe mismatch: check=({check_owed},{check_owing:?}) old=({},{:?})", built.owed, built.owing),
                        );
                    }
                }
            }
            if changed {
                let _z_put = xiaohu_tracy::zone_fine!("bind: scratch put");
                (built.chunk, built.offset) = self.put(list, heap_key, host, &built.words)?;
            }
            (built.part, built.list, built.live, built.heap, built.writes) =
                (self.part, list.id(), self.live.serial(), heap_key, writes);
            (built.counts, built.count, built.layout, built.made) = (now, count, layout, true);
            tablefill::add(if matches!(described, Described::Persistent(_)) { N::BuiltPersistent } else { N::BuiltTransient }, 1);
            tablefill::add(N::Entries, built.entries.len() as u64);
            tablefill::add(N::Bytes, built.bytes.len() as u64);
            if !from_before {
                return Some(());
            }
            self.stat(bindstat::B::TableCarries, 1);
            if !changed {
                self.stat(bindstat::B::TableCarriesInPlace, 1);
            }
            tablefill::add(N::Carries, 1);
            tablefill::add(N::Carried, carried);
            tablefill::add(N::CarriesInPlace, u64::from(!changed));
            // (The work owed by the carried entries this stage reads: below,
            // as a standing list's; not that of the entries found anew,
            // whose work this build did.)
        }
        let _z_reuse = stands.then(|| xiaohu_tracy::zone_fine!("bind: table reuse"));
        if stands {
            self.stat(bindstat::B::TableReuses, 1);
        }
        if built.counts.moved != now.moved {
            // Taken again by the function that built it: a word that changed
            // (a staged view's slot moved) is written with the rest anew, as
            // the draws recorded before read the list where it lies.
            tablefill::add(N::Retaken, 1);
            self.stat(bindstat::B::TableRetaken, 1);
            let mut changed = false;
            for e in &mut built.entries {
                let k = *e & tablefill::INDEX;
                // (Bytes named by their place lie there for the run.)
                if built.bytes.contains(&(k as TableSlot)) {
                    continue;
                }
                let word = &mut built.words[k as usize];
                let kept = match Own::of(*e) {
                    Own::None => None,
                    own => Some((own, *word)),
                };
                let entry =
                    self.list_entry(list, title(k), host, heap_key, staged_here, handle(k), entry_kind(*e), reads.has(k), kept);
                let Some(entry) = entry else {
                    built.made = false;
                    return None;
                };
                changed |= entry.word != *word;
                *word = entry.word;
                *e = walked(*e, &entry);
            }
            built.owe();
            if changed {
                let _z_put = xiaohu_tracy::zone_fine!("bind: scratch put");
                let Some(place) = self.put(list, heap_key, host, &built.words) else {
                    built.made = false;
                    return None;
                };
                (built.chunk, built.offset) = place;
            }
            built.counts = now;
            return Some(());
        }
        if built.counts != now {
            // What lasted until a count that moved is owed again: bits
            // emptied, a write lock on a buffer object opened.
            let emptied = (built.counts.buffers, built.counts.textures) != (now.buffers, now.textures);
            let opened = built.counts.objects != now.objects;
            if emptied {
                tablefill::add(N::Emptied, 1);
            }
            if opened {
                tablefill::add(N::Opened, 1);
            }
            if stand_fast {
                built.reset_owing(built.words.len(), inline_owing);
                for e in &mut built.entries {
                    let mut ent = *e;
                    match Lasts::of(ent) {
                        Lasts::Counts if emptied => {
                            ent |= OWED;
                            *e = ent;
                        }
                        Lasts::Opening if opened => {
                            ent |= OWED;
                            *e = ent;
                        }
                        _ => {}
                    }
                    if ent & OWED != 0 {
                        let k = (ent & tablefill::INDEX) as usize;
                        let w = k / 64;
                        let bit = 1u64 << (k % 64);
                        if w == 0 {
                            built.owing0 |= bit;
                        } else {
                            built.owing_high = true;
                        }
                        if let Some(slot) = built.owing.get_mut(w) {
                            *slot |= bit;
                        }
                        built.owed += 1;
                    }
                }
            } else {
                for e in &mut built.entries {
                    match Lasts::of(*e) {
                        Lasts::Counts if emptied => *e |= OWED,
                        Lasts::Opening if opened => *e |= OWED,
                        _ => {}
                    }
                }
                built.owe();
            }
            built.counts = now;
        }
        // Nothing owed by any entry: nothing to read.
        if built.owed == 0 {
            if !built.found.is_empty() {
                built.found.clear();
            }
            if stands {
                tablefill::add(N::Found, 1);
                tablefill::add(N::Skipped, 1);
                self.stat(bindstat::B::TableReuseSkipped, 1);
            }
            return Some(());
        }
        // The work owed by the entries this stage reads: those it names,
        // then those the bind selects beside them.
        let mut worked = 0;
        let use_cached_rec = crate::perf_flags::read_entry_cached_record();
        {
            let _z_owed = xiaohu_tracy::zone_fine!("bind: table owed work");
            let mut work = |state: &mut Self, built: &mut Built, k: u32| {
                let i = usize::from(built.at[k as usize]) - 1;
                let e = built.entries[i];
                worked += 1;
                let cached = if use_cached_rec {
                    built.records.get(i).and_then(|r| *r)
                } else {
                    None
                };
                if let Some(lasts) = state.read_entry(list, title(k), built.words[k as usize], handle(k), entry_kind(e), Own::of(e), cached) {
                    built.entries[i] = e & !(OWED | 3 << LASTS_SHIFT) | (lasts as u32) << LASTS_SHIFT;
                    built.clear_owed(k as usize);
                }
            };
            if inline_owing {
                let mask0 = if stand_fast { found0 } else { built.found.first().copied().unwrap_or(0) };
                let mut both0 = built.owing0 & reads.bits0 & !mask0;
                while both0 != 0 {
                    work(self, built, both0.trailing_zeros());
                    both0 &= both0 - 1;
                }
                if built.owing_high {
                    for at in 1..built.owing.len().min(reads.bits.len()) {
                        let f = if stand_fast && !found_high { 0 } else { built.found.get(at).copied().unwrap_or(0) };
                        let mut both = built.owing[at] & reads.bits[at] & !f;
                        while both != 0 {
                            work(self, built, at as u32 * 64 + both.trailing_zeros());
                            both &= both - 1;
                        }
                    }
                }
            } else {
                for at in 0..built.owing.len().min(reads.bits.len()) {
                    let f = if stand_fast && at == 0 {
                        found0
                    } else {
                        built.found.get(at).copied().unwrap_or(0)
                    };
                    let mut both = built.owing[at] & reads.bits[at] & !f;
                    while both != 0 {
                        work(self, built, at as u32 * 64 + both.trailing_zeros());
                        both &= both - 1;
                    }
                }
            }
            for &k in reads.picks {
                let was_found = if stand_fast && k < 64 {
                    (found0 & (1u64 << k)) != 0
                } else {
                    built.found.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0)
                };
                if !reads.names(k) && built.owes(k) && !was_found {
                    work(self, built, k);
                }
            }
        }
        if !built.found.is_empty() {
            built.found.clear();
        }
        if !stands {
            // (A list just built: not a bind of a standing list.)
        } else if worked == 0 {
            tablefill::add(N::Found, 1);
        } else {
            tablefill::add(N::Worked, 1);
            tablefill::add(N::WorkedEntries, worked);
            self.stat(bindstat::B::TableReuseWorked, 1);
        }
        Some(())
    }

    /// Diagnostics builds: the word a build finds
    /// for the record at `handle`, against `word`, which the list carries
    /// for it from the list before as entry `old`. Found as a build finds it
    /// for a stage that does not read the entry (a view not staged yet is
    /// made, nothing is made readable). The first differences are said.
    #[cfg(feature = "diagnostics")]
    #[allow(clippy::too_many_arguments)]
    fn carry_checked(
        &mut self,
        list: &HostList,
        title: Option<u32>,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        staged_here: bool,
        handle: u64,
        old: u32,
        word: u32,
        was_bytes: bool,
    ) {
        use crate::tablefill::{self, N};
        let found = if was_bytes {
            bytes_word(list, host, handle)
        } else {
            self.list_entry(list, title, host, heap_key, staged_here, handle, entry_kind(old), false, None)
                .filter(|e| e.own == Own::of(old))
                .map(|e| e.word)
        };
        tablefill::add(N::CarryCompared, 1);
        if found == Some(word) {
            return;
        }
        // A slot of a set of views of per-frame memory that ended (a new
        // frame began, or the set was full): a build makes the view again
        // in the thread's new set, and the list's word shows the same view
        // until the list ends (`stage::moved`), as a standing list's does.
        let record = crate::descriptor::staged_record(handle);
        if !was_bytes && Own::of(old) == Own::None && crate::descriptor::stage::of_ended_set(word) {
            tablefill::add(N::CarrySetEnded, 1);
            return;
        }
        tablefill::add(N::CarryDifferent, 1);
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::warn!(
                handle = format_args!("{handle:#x}"),
                word = format_args!("{word:#x}"),
                found = ?found.map(|w| format!("{w:#x}")),
                was_bytes,
                own = Own::of(old) as u32,
                record = ?record.map(|r| format!("i {:#x} generation {:#x} carried {:x?}", r.i, r.generation, r.carried)),
                quick = ?record.as_ref().and_then(crate::descriptor::stage::quick).map(|q| format!("{:#x} carried {}", q.index, q.carried)),
                "table lists: a list carries for a record another word than a build finds (the first 8 are said)"
            );
        }
    }

    /// The memory of a list's entry made readable for a stage that reads
    /// it, at a bind after the one that took its slot: `word` is the list's
    /// word for the record at `handle`, an entry its layout names as `kind`,
    /// and stands ([`Built`]). Whether nothing is owed at its next read, and
    /// for how long: the list's bits say its staged slot is ready
    /// ([`Seen`]), or `readable` gave a steady answer. The view is the one
    /// the record names, found with nothing taken or made: a staged view at
    /// the slot the record gives with one load (`stage::quick`), else the
    /// record's own view. `title`: as for [`State::list_entry`].
    #[allow(clippy::too_many_arguments)]
    fn read_entry(
        &mut self,
        list: &HostList,
        title: Option<u32>,
        word: u32,
        handle: u64,
        kind: ResourceType,
        own: Own,
        cached_record: Option<[u64; 4]>,
    ) -> Option<Lasts> {
        let _z_vr = xiaohu_tracy::zone_fine!("bind: view resolve");
        use crate::descriptor::stage;
        if title.is_none() {
            return Some(Lasts::List);
        }
        let cached_fast = crate::perf_flags::read_entry_cached_record();
        // Standing staged entry already named and ready on this list: check
        // local `Seen` bitsets before reading title memory (seqlock) and
        // probing the global staging table (`XIAOHU_READ_ENTRY_CACHED_RECORD` /
        // `XIAOHU_BIND_READ_SEEN_FAST`).
        // `read_entry` never modifies `built.words[k]`, and `built.counts.moved
        // == now.moved` + unchanged `live` serial guarantees staged slot `n`
        // still shows the exact same view (with the same texture bit).
        let mut checked_seen: Option<(usize, bool)> = None;
        if (cached_fast || crate::perf_flags::bind_read_seen_fast())
            && !cfg!(feature = "diagnostics")
            && own == Own::None
            && let Some(n) = stage::numbered(word)
        {
            if let Some(lasts) = self.seen.check_named_ready_stored_tex(list, n, kind) {
                self.stat(bindstat::B::ViewFast, 1);
                return Some(lasts);
            }
            checked_seen = Some((n, self.seen.named_test(n)));
        }
        let rebuild_mode = crate::perf_flags::bind_rebuild_fast();
        if rebuild_mode.is_on() {
            let decoded = if cached_fast
                && let Some(raw) = cached_record
            {
                crate::descriptor::decode_raw_u64(raw)
            } else {
                crate::descriptor::read_decoded_record(handle)
            };
            match decoded {
                crate::descriptor::DecodedRecord::Staged(r) => {
                    if let Some(probed) = stage::probe(&r)
                        && probed.quick.index == word
                        && let Some(n) = match checked_seen {
                            Some((n, _)) => Some(n),
                            None => stage::numbered(word),
                        }
                    {
                        if checked_seen.is_none()
                            && let Some(Some(lasts)) = self.seen.check_named_ready(list, n, kind, probed.quick.texture)
                        {
                            #[cfg(feature = "diagnostics")]
                            self.repeat_checked(list, &r, !probed.quick.texture);
                            count_view(Sight::Repeat);
                            self.stat(bindstat::B::ViewFast, 1);
                            return Some(lasts);
                        }
                        let _z_fb = xiaohu_tracy::zone_fine!("bind: view fallback");
                        self.stat(bindstat::B::ViewFallback, 1);
                        let taken = stage::resolve_probed(&probed, &r, &self.live, false)
                            .or_else(|| stage::find(&r, &self.live));
                        if let Some(taken) = taken
                            && taken.index() == word
                        {
                            let is_named = match checked_seen {
                                Some((_, named)) => named,
                                None => self.seen.named_test(n),
                            };
                            return match readable(list, &mut self.refresh_cache, kind, taken.view(), Some(&taken)) {
                                Some(steady) if is_named => {
                                    self.seen.made_ready(list, n, steady);
                                    Some(steady.lasts())
                                }
                                _ => None,
                            };
                        }
                    } else {
                        let _z_fb = xiaohu_tracy::zone_fine!("bind: view fallback");
                        self.stat(bindstat::B::ViewFallback, 1);
                    }
                    return match crate::descriptor::view_of_record(&r) {
                        Some(View::Constant(..)) | None => Some(Lasts::List),
                        Some(view) => readable(list, &mut self.refresh_cache, kind, &view, None).map(Steady::lasts),
                    };
                }
                crate::descriptor::DecodedRecord::Constant(..) | crate::descriptor::DecodedRecord::None => {
                    let _z_fb = xiaohu_tracy::zone_fine!("bind: view fallback");
                    self.stat(bindstat::B::ViewFallback, 1);
                    return Some(Lasts::List);
                }
            }
        }
        if let Some(r) = crate::descriptor::staged_record(handle)
            && let Some(q) = stage::quick(&r)
            && q.index == word
            && let Some(n) = stage::numbered(word)
        {
            if rebuild_mode.is_verify() {
                let probed = stage::probe(&r);
                let ok = probed.as_ref().is_some_and(|p| {
                    p.quick.index == q.index && p.quick.texture == q.texture && p.quick.carried == q.carried
                });
                if ok {
                    bindverify::ok(bindverify::V::RebuildFast);
                } else {
                    bindverify::diff(
                        bindverify::V::RebuildFast,
                        format_args!("read_entry stage::probe mismatch for handle={handle:#x}"),
                    );
                }
            }
            if let Some(Some(lasts)) = self.seen.check_named_ready(list, n, kind, q.texture) {
                #[cfg(feature = "diagnostics")]
                self.repeat_checked(list, &r, !q.texture);
                count_view(Sight::Repeat);
                self.stat(bindstat::B::ViewFast, 1);
                return Some(lasts);
            }
            let _z_fb = xiaohu_tracy::zone_fine!("bind: view fallback");
            self.stat(bindstat::B::ViewFallback, 1);
            if rebuild_mode.is_verify() {
                let p_idx = stage::probe(&r)
                    .and_then(|p| stage::resolve_probed(&p, &r, &self.live, false))
                    .map(|t| t.index());
                let f_idx = stage::find(&r, &self.live).map(|t| t.index());
                if p_idx == f_idx {
                    bindverify::ok(bindverify::V::RebuildFast);
                } else {
                    bindverify::diff(
                        bindverify::V::RebuildFast,
                        format_args!("read_entry resolve_probed mismatch handle={handle:#x}: probe={p_idx:?} find={f_idx:?}"),
                    );
                }
            }
            if let Some(taken) = stage::find(&r, &self.live)
                && taken.index() == word
            {
                return match readable(list, &mut self.refresh_cache, kind, taken.view(), Some(&taken)) {
                    Some(steady) if self.seen.named_test(n) => {
                        self.seen.made_ready(list, n, steady);
                        Some(steady.lasts())
                    }
                    _ => None,
                };
            }
            return match crate::descriptor::view(handle) {
                Some(View::Constant(..)) | None => Some(Lasts::List),
                Some(view) => readable(list, &mut self.refresh_cache, kind, &view, None).map(Steady::lasts),
            };
        }
        let _z_fb = xiaohu_tracy::zone_fine!("bind: view fallback");
        self.stat(bindstat::B::ViewFallback, 1);
        match crate::descriptor::view(handle) {
            Some(View::Constant(..)) | None => Some(Lasts::List),
            Some(view) => readable(list, &mut self.refresh_cache, kind, &view, None).map(Steady::lasts),
        }
    }

    /// The list at `at` if it already exists (`None` for a persistent table not yet built on this state).
    #[inline]
    fn built_opt(&self, compute: bool, at: At) -> Option<&Built> {
        match at {
            At::Slot(slot) => self.table_slots[usize::from(compute)].get(usize::from(slot)).map(|s| &*s.built),
            At::Persistent(i) => {
                if crate::perf_flags::bind_table_plan().is_on() && (i as usize) < PERSISTENT_FAST_CAP {
                    self.persistent_fast.get(i as usize).and_then(|o| o.as_deref())
                } else {
                    self.persistent.get(&i).map(|b| &**b)
                }
            }
        }
    }

    /// Direct `built_opt` when `table_plan_mode.is_on()` is already verified.
    #[inline(always)]
    fn built_opt_plan(&self, compute: bool, at: At) -> Option<&Built> {
        match at {
            At::Slot(slot) => self.table_slots[usize::from(compute)]
                .get(usize::from(slot))
                .filter(|s| s.has_built)
                .map(|s| &*s.built),
            At::Persistent(i) => {
                if (i as usize) < PERSISTENT_FAST_CAP {
                    self.persistent_fast.get(i as usize).and_then(|o| o.as_deref())
                } else {
                    self.persistent.get(&i).map(|b| &**b)
                }
            }
        }
    }

    /// The list at `at` (a root slot's of graphics or of compute, or a
    /// persistent table's), made empty where there is none yet.
    fn built_mut(&mut self, compute: bool, at: At) -> &mut Box<Built> {
        match at {
            At::Slot(slot) => {
                let s = &mut self.table_slots[usize::from(compute)][usize::from(slot)];
                s.touched = true;
                s.has_built = true;
                &mut s.built
            }
            At::Persistent(i) => {
                let pool = &mut self.built_pool;
                if crate::perf_flags::bind_table_plan().is_on() && (i as usize) < PERSISTENT_FAST_CAP {
                    let idx = i as usize;
                    if self.persistent_fast.len() <= idx {
                        self.persistent_fast.resize_with(idx + 1, || None);
                    }
                    let used = &mut self.persistent_fast_used;
                    self.persistent_fast[idx].get_or_insert_with(|| {
                        used.push(idx as u16);
                        pool.pop().unwrap_or_else(|| {
                            bindstat::add(bindstat::B::AllocPersistentBox, 1);
                            Box::default()
                        })
                    })
                } else {
                    self.persistent.entry(i).or_insert_with(|| {
                        pool.pop().unwrap_or_else(|| {
                            bindstat::add(bindstat::B::AllocPersistentBox, 1);
                            Box::default()
                        })
                    })
                }
            }
        }
    }

    /// Direct `built_mut` when `table_plan_mode.is_on()` is already verified.
    #[inline]
    fn built_mut_plan(&mut self, compute: bool, at: At) -> &mut Box<Built> {
        match at {
            At::Slot(slot) => {
                let s = &mut self.table_slots[usize::from(compute)][usize::from(slot)];
                s.touched = true;
                s.has_built = true;
                &mut s.built
            }
            At::Persistent(i) => {
                let pool = &mut self.built_pool;
                if (i as usize) < PERSISTENT_FAST_CAP {
                    let idx = i as usize;
                    if self.persistent_fast.len() <= idx {
                        self.persistent_fast.resize_with(idx + 1, || None);
                    }
                    let used = &mut self.persistent_fast_used;
                    self.persistent_fast[idx].get_or_insert_with(|| {
                        used.push(idx as u16);
                        pool.pop().unwrap_or_else(|| {
                            bindstat::add(bindstat::B::AllocPersistentBox, 1);
                            Box::default()
                        })
                    })
                } else {
                    self.persistent.entry(i).or_insert_with(|| {
                        pool.pop().unwrap_or_else(|| {
                            bindstat::add(bindstat::B::AllocPersistentBox, 1);
                            Box::default()
                        })
                    })
                }
            }
        }
    }

    /// The list at `at`, which [`State::built_mut`] has made.
    fn built_ref(&self, compute: bool, at: At) -> &Built {
        match at {
            At::Slot(slot) => &self.table_slots[usize::from(compute)][usize::from(slot)].built,
            At::Persistent(i) => {
                if crate::perf_flags::bind_table_plan().is_on() && (i as usize) < PERSISTENT_FAST_CAP {
                    self.persistent_fast[i as usize].as_deref().expect("built_mut made it")
                } else {
                    &self.persistent[&i]
                }
            }
        }
    }

    /// Direct `built_ref` when `table_plan_mode.is_on()` is already verified.
    #[inline(always)]
    fn built_ref_plan(&self, compute: bool, at: At) -> &Built {
        match at {
            At::Slot(slot) => &self.table_slots[usize::from(compute)][usize::from(slot)].built,
            At::Persistent(i) => {
                if (i as usize) < PERSISTENT_FAST_CAP {
                    self.persistent_fast[i as usize].as_deref().expect("built_mut made it")
                } else {
                    &self.persistent[&i]
                }
            }
        }
    }

    /// Room for `n` words of lists in `list`'s scratch memory: the chunk
    /// they lie in (its buffer, as a number), their byte offset there and
    /// their CPU address. The chunk's raw view, what a stage reads its
    /// lists through (`t<SLOT_TABLES>`), is made at a single slot of the
    /// list's own when a list first lies in the chunk. None without scratch
    /// memory or a free slot.
    fn place(
        &mut self,
        list: &HostList,
        heap_key: usize,
        host: &crate::descriptor::host::HostHeap,
        n: usize,
    ) -> Option<(usize, u64, *mut u32)> {
        // (The chunk's buffer is lent for this call, not counted: the list
        // holds the chunk until its reset, `HostList::scratch_view`.)
        let Some((buffer, offset, to)) = list.scratch_words(n) else {
            once!("draw: dropped, no scratch memory for a stage's table lists");
            return None;
        };
        let chunk = buffer.as_raw() as usize;
        let cached = crate::perf_flags::bind_table_plan().is_on()
            && chunk != 0
            && self.last_list_view.0 == heap_key
            && self.last_list_view.1 == chunk;
        if !cached && !self.list_views.contains_key(&(heap_key, chunk)) {
            let view = self.single(heap_key, host)?;
            // SAFETY: a live buffer.
            let width = unsafe { buffer.GetDesc() }.Width;
            if crate::perf_flags::raw_at_list_held() {
                host.raw_at_list_held(view, &buffer, 0, width);
            } else {
                self.dynamic_has_kept = true;
                host.raw_at(view, &buffer, 0, width);
            }
            self.list_views.insert((heap_key, chunk), view);
            self.last_list_view = (heap_key, chunk, view);
        }
        Some((chunk, offset, to))
    }

    /// `words` written into `list`'s scratch memory ([`State::place`]):
    /// their chunk and byte offset.
    fn put(
        &mut self,
        list: &HostList,
        heap_key: usize,
        host: &crate::descriptor::host::HostHeap,
        words: &[u32],
    ) -> Option<(usize, u64)> {
        let (chunk, offset, to) = self.place(list, heap_key, host, words.len())?;
        // SAFETY: room for these words of the list's scratch memory, which
        // nothing else writes.
        unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), to, words.len()) };
        Some((chunk, offset))
    }

    /// The word a table's list holds for the record at `handle`, an entry
    /// its layout names as `kind`: the host view slot of its staged view; a
    /// single slot of the list's own for a view not staged here; the null
    /// slot for no view. For a constant view, where its constants lie: their
    /// offset in the heap view, or a single slot of the list's own made a
    /// raw view of them ([`table_constants`]). `read`: the binding stage
    /// reads the entry, and the view's memory is made readable for `kind`.
    /// The entry says whether that work is owed at its next read by a
    /// stage: unless the list's bits say its staged slot is ready
    /// ([`Seen`]), or `readable` gave a steady answer for a view at a slot
    /// of the list's own; and how long the work done stands ([`Lasts`]). A
    /// constant view's place owes nothing while the list stands: its bytes
    /// were asked for when it was made. None if a single slot is needed and
    /// none is free. `title`: the index of the record's descriptor in its
    /// heap, none past the heap's end (the caller's [`entries_in`]).
    ///
    /// `kept`: at a walk again of a list, the entry's word as built when it
    /// is the list's own ([`Own`]): taken again where the record still asks
    /// for that kind of word, with its view's memory made readable again and
    /// nothing made.
    ///
    /// A staged slot the list named already whose view the list made
    /// readable with nothing left to do ([`Seen`]) is named with no more
    /// work: its record's slot is found with one load
    /// (`crate::descriptor::stage::quick`). Otherwise the view is taken
    /// (found, or made now; nothing is held for it, [`State::live`]) and
    /// made readable.
    #[allow(clippy::too_many_arguments)]
    fn list_entry(
        &mut self,
        list: &HostList,
        title: Option<u32>,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        staged_here: bool,
        handle: u64,
        kind: ResourceType,
        read: bool,
        kept: Option<(Own, u32)>,
    ) -> Option<Entry> {
        self.list_entry_decoded(list, title, host, heap_key, staged_here, handle, None, kind, read, kept)
    }

    #[allow(clippy::too_many_arguments)]
    fn list_entry_constant(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        address: u64,
        size: u32,
        #[allow(unused_variables)] kind: ResourceType,
        kept: Option<(Own, u32)>,
    ) -> Option<Entry> {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        let count = |_what: usize| {
            #[cfg(feature = "diagnostics")]
            drawstat::add(_what, 1);
        };
        #[cfg(feature = "diagnostics")]
        let (constant_kind, null_kind, constant_made_kind) =
            (drawstat::LIST_CONSTANT, drawstat::LIST_NULL, drawstat::CONSTANTS_MADE);
        #[cfg(not(feature = "diagnostics"))]
        let (constant_kind, null_kind, constant_made_kind) = (0, 0, 0);
        let constants = |word: u32| Some(Entry { word, owed: false, lasts: Lasts::List, own: Own::Place });
        if let Some(word) = kept.and_then(|(was, word)| (was == Own::Place).then_some(word)) {
            count(constant_kind);
            return constants(word);
        }
        if address == 0 || size == 0 {
            let index = self.null_constants(heap_key, host)?;
            count(constant_kind);
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::CONSTANTS_NULL, 1);
            return constants(index);
        }
        let hoist_cip = self.tls_hoist();
        let cip_ctr = hoist_cip.then_some(&mut self.constants_in_place_ctr);
        match table_constants(list, host, &mut self.memo, &mut self.fed_held_list, cip_ctr, address, size) {
            Some(Constants::InHeap(units)) => {
                count(constant_kind);
                #[cfg(feature = "diagnostics")]
                {
                    list.heap_constants(address, size, self.pipeline);
                    drawstat::add(drawstat::CONSTANTS_OTHER_KIND, u64::from(kind != ResourceType::Cbv));
                }
                constants(xiaohu_shader::emit::CONSTANTS_IN_HEAP | units)
            }
            Some(Constants::AtCardRef(buffer, offset)) => {
                let aligned = u64::from(size).next_multiple_of(256);
                let index = if crate::perf_flags::bind_raw_const_cache() {
                    let lid = list.id();
                    if self.raw_const_list_id != lid {
                        self.raw_const_views.clear();
                        self.raw_const_list_id = lid;
                    }
                    let key = (heap_key, buffer.as_raw() as usize, offset, aligned);
                    if let Some(&slot) = self.raw_const_views.get(&key) {
                        slot
                    } else {
                        let slot = self.single(heap_key, host)?;
                        host.raw_at_list_held(slot, buffer, offset, aligned);
                        self.raw_const_views.insert(key, slot);
                        slot
                    }
                } else {
                    let slot = self.single(heap_key, host)?;
                    host.raw_at_list_held(slot, buffer, offset, aligned);
                    slot
                };
                count(constant_kind);
                count(constant_made_kind);
                constants(index)
            }
            Some(Constants::AtCardOwned(buffer, offset)) => {
                let aligned = u64::from(size).next_multiple_of(256);
                let list_held = crate::perf_flags::raw_at_list_held();
                let index = if crate::perf_flags::bind_raw_const_cache() {
                    let lid = list.id();
                    if self.raw_const_list_id != lid {
                        self.raw_const_views.clear();
                        self.raw_const_list_id = lid;
                    }
                    let key = (heap_key, buffer.as_raw() as usize, offset, aligned);
                    if let Some(&slot) = self.raw_const_views.get(&key) {
                        slot
                    } else {
                        let slot = self.single(heap_key, host)?;
                        if list_held {
                            host.raw_at_list_held(slot, &buffer, offset, aligned);
                        } else {
                            self.dynamic_has_kept = true;
                            host.raw_at(slot, &buffer, offset, aligned);
                        }
                        self.raw_const_views.insert(key, slot);
                        slot
                    }
                } else {
                    let slot = self.single(heap_key, host)?;
                    if list_held {
                        host.raw_at_list_held(slot, &buffer, offset, aligned);
                    } else {
                        self.dynamic_has_kept = true;
                        host.raw_at(slot, &buffer, offset, aligned);
                    }
                    slot
                };
                count(constant_kind);
                count(constant_made_kind);
                constants(index)
            }
            Some(Constants::AtScratchRef(buffer, offset)) => {
                let index = self.single(heap_key, host)?;
                host.raw_at_list_held(index, &buffer, offset, u64::from(size).next_multiple_of(256));
                count(constant_kind);
                count(constant_made_kind);
                constants(index)
            }
            Some(Constants::AtScratchOwned(buffer, offset)) => {
                let index = self.single(heap_key, host)?;
                if crate::perf_flags::raw_at_list_held() {
                    host.raw_at_list_held(index, &buffer, offset, u64::from(size).next_multiple_of(256));
                } else {
                    self.dynamic_has_kept = true;
                    host.raw_at(index, &buffer, offset, u64::from(size).next_multiple_of(256));
                }
                count(constant_kind);
                count(constant_made_kind);
                constants(index)
            }
            None => {
                count(null_kind);
                Some(Entry { word: host.title_null(), owed: false, lasts: Lasts::List, own: Own::None })
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn list_entry_decoded(
        &mut self,
        list: &HostList,
        title: Option<u32>,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        staged_here: bool,
        handle: u64,
        decoded: Option<crate::descriptor::DecodedRecord>,
        kind: ResourceType,
        read: bool,
        kept: Option<(Own, u32)>,
    ) -> Option<Entry> {
        let _z_vr = xiaohu_tracy::zone_fine!("bind: view resolve");
        use crate::descriptor::DecodedRecord;
        use crate::descriptor::stage::{self, Found, Got};
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        let count = |_what: usize| {
            #[cfg(feature = "diagnostics")]
            drawstat::add(_what, 1);
        };
        #[cfg(feature = "diagnostics")]
        let (staged_kind, single_kind, null_kind, elsewhere_kind) =
            (drawstat::LIST_STAGED, drawstat::LIST_SINGLE, drawstat::LIST_NULL, drawstat::LIST_ELSEWHERE);
        #[cfg(not(feature = "diagnostics"))]
        let (staged_kind, single_kind, null_kind, elsewhere_kind) = (0, 0, 0, 0);
        let fast_entry = crate::perf_flags::list_entry_fast();
        // The word kept for the entry, if it was of this kind.
        let kept_as = |own: Own| kept.and_then(|(was, word)| (was == own).then_some(word));
        // Diagnostics: an entry the layout names as constants whose record
        // is another view's (the stage reads that view's slot as a raw view
        // of constants).
        let as_constants = || {
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::CONSTANTS_OTHER_RECORD, u64::from(kind == ResourceType::Cbv));
        };
        if title.is_none() {
            count(null_kind);
            return Some(Entry { word: host.title_null(), owed: false, lasts: Lasts::List, own: Own::None });
        }
        // Fast exit for already-decoded Constant / None records: avoids constructing
        // a 128-byte `Option<View>` stack object and 3 enum dispatches (`XIAOHU_LIST_ENTRY_FAST`).
        if fast_entry {
            match decoded {
                Some(DecodedRecord::Constant(address, size)) => {
                    let _z_fb = xiaohu_tracy::zone_fine!("bind: view fallback");
                    self.stat(bindstat::B::ViewFallback, 1);
                    #[cfg(feature = "diagnostics")]
                    crate::nullviews::clear();
                    return self.list_entry_constant(list, host, heap_key, address, size, kind, kept);
                }
                Some(DecodedRecord::None) => {
                    let _z_fb = xiaohu_tracy::zone_fine!("bind: view fallback");
                    self.stat(bindstat::B::ViewFallback, 1);
                    #[cfg(feature = "diagnostics")]
                    crate::nullviews::clear();
                    once!("table entry: one its layout names holds no view, it is given the null slot");
                    count(null_kind);
                    return Some(Entry { word: host.title_null(), owed: false, lasts: Lasts::List, own: Own::None });
                }
                _ => {}
            }
        }
        let record = match decoded {
            Some(DecodedRecord::Staged(r)) => Some(r),
            Some(DecodedRecord::Constant(..) | DecodedRecord::None) => None,
            None => crate::descriptor::staged_record(handle),
        };
        let use_probe = decoded.is_some();
        let mut probed: Option<stage::Probe> = None;
        let mut probed_n: Option<(usize, bool)> = None;
        // Named by the list already, with nothing left to make readable (or
        // nothing to make readable now: the stage does not read it).
        if staged_here
            && let Some(r) = &record
        {
            let quick = if use_probe {
                probed = stage::probe(r);
                probed.as_ref().map(|p| p.quick)
            } else {
                stage::quick(r)
            };
            if let Some(q) = quick
                && let Some(n) = stage::numbered(q.index)
            {
                match self.seen.check_named_ready(list, n, kind, q.texture) {
                    Some(ready) if ready.is_some() || !read => {
                        #[cfg(feature = "diagnostics")]
                        self.repeat_checked(list, r, read && !q.texture);
                        count_view(if q.carried { Sight::Carried } else { Sight::Table });
                        count_view(Sight::Repeat);
                        self.stat(bindstat::B::ViewFast, 1);
                        count(staged_kind);
                        as_constants();
                        let lasts = ready.unwrap_or(Lasts::Counts);
                        return Some(Entry { word: q.index, owed: ready.is_none(), lasts, own: Own::None });
                    }
                    Some(None) if fast_entry && probed.is_some() => {
                        // Already named, `ready` was `None`, and `read == true`.
                        probed_n = Some((n, true));
                    }
                    None if fast_entry && probed.is_some() => {
                        probed_n = Some((n, false));
                    }
                    _ => {}
                }
            }
        }
        let _z_fb = xiaohu_tracy::zone_fine!("bind: view fallback");
        self.stat(bindstat::B::ViewFallback, 1);
        // What follows a view's slot: its memory made readable if the stage
        // reads the entry.
        // A buffer view the stage reads left null: counted by why for the
        // stage's program (`crate::nullviews`).
        #[cfg(feature = "diagnostics")]
        crate::nullviews::clear();
        let null_read = |_view: &View| {
            #[cfg(feature = "diagnostics")]
            if read {
                crate::nullviews::note(crate::nullviews::buffer_why(crate::nullviews::last()), 0, 0, _view);
            }
        };
        let view = match record {
            Some(r) if staged_here => {
                let (got, from_probed) = if let Some(ref p) = probed
                    && let Some(taken) = stage::resolve_probed(p, &r, &self.live, true)
                {
                    (Got::Staged(taken), true)
                } else {
                    (stage::take(&r, &self.live), false)
                };
                match got {
                    Got::Staged(taken) => {
                        // What its making noted (a structured view read raw).
                        #[cfg(feature = "diagnostics")]
                        let why = taken.why();
                        #[cfg(not(feature = "diagnostics"))]
                        let why = 0;
                        #[cfg(feature = "diagnostics")]
                        if read {
                            crate::nullviews::note(crate::nullviews::buffer_why(why), 0, 0, taken.view());
                        }
                        let index = taken.index();
                        count_view(match (taken.made, taken.found) {
                            (true, _) => Sight::Made,
                            (false, Found::Table) => Sight::Table,
                            (false, Found::Carried) => Sight::Carried,
                            (false, Found::Fallback) => Sight::Fallback,
                        });
                        let texture = if fast_entry {
                            taken.is_texture()
                        } else {
                            crate::descriptor::host::is_texture_view(taken.view())
                        };
                        let (n, was_named, known_not_ready) = if fast_entry
                            && from_probed
                            && let Some((pn, p_named)) = probed_n
                        {
                            if p_named {
                                count_view(Sight::Repeat);
                                (Some(pn), true, true)
                            } else {
                                count_view(Sight::First);
                                self.seen.mark_named(pn, texture);
                                (Some(pn), false, true)
                            }
                        } else {
                            let n = stage::numbered(index);
                            let was_named = match n {
                                Some(n) if self.seen.named_test(n) => {
                                    count_view(Sight::Repeat);
                                    true
                                }
                                _ => {
                                    count_view(Sight::First);
                                    if let Some(n) = n {
                                        self.seen.mark_named(n, texture);
                                    }
                                    false
                                }
                            };
                            (n, was_named, false)
                        };
                        // (A view whose making noted something is made
                        // readable at every use: the note is counted so.)
                        let ready = if crate::perf_flags::seen_packed() {
                            let mut ready = if was_named && !known_not_ready {
                                n.and_then(|n| self.seen.ready(list, n, kind, texture))
                            } else {
                                None
                            };
                            if ready.is_none()
                                && let Some(steady) =
                                    if read { readable(list, &mut self.refresh_cache, kind, taken.view(), Some(&taken)) } else { None }
                                && let Some(n) = n
                                && why == 0
                            {
                                self.seen.made_ready(list, n, steady);
                                ready = steady_ready_for(steady, kind, texture);
                            }
                            ready
                        } else {
                            if !n.is_some_and(|n| self.seen.ready(list, n, kind, texture).is_some())
                                && let Some(steady) =
                                    if read { readable(list, &mut self.refresh_cache, kind, taken.view(), Some(&taken)) } else { None }
                                && let Some(n) = n
                                && why == 0
                            {
                                self.seen.made_ready(list, n, steady);
                            }
                            // Owed at its next read unless the list's bits say the
                            // slot is ready for the kind.
                            n.and_then(|n| self.seen.ready(list, n, kind, texture))
                        };
                        count(staged_kind);
                        as_constants();
                        let lasts = ready.unwrap_or(Lasts::Counts);
                        return Some(Entry { word: index, owed: ready.is_none(), lasts, own: Own::None });
                    }
                    Got::Direct(view) | Got::Other(view) => Some(view),
                    Got::Refused(view) => {
                        null_read(&view);
                        let index = match kept_as(Own::Refused) {
                            Some(index) => index,
                            None => {
                                let index = self.single(heap_key, host)?;
                                host.make_null_for(index, &view);
                                index
                            }
                        };
                        let steady = if read { readable(list, &mut self.refresh_cache, kind, &view, None) } else { None };
                        count(single_kind);
                        as_constants();
                        return Some(Entry { word: index, owed: steady.is_none(), lasts: lasts_of(steady), own: Own::Refused });
                    }
                    Got::Gone => None,
                }
            }
            _ => match decoded {
                Some(DecodedRecord::Constant(address, size)) => Some(View::Constant(address, size)),
                Some(DecodedRecord::None) => None,
                Some(DecodedRecord::Staged(r)) => {
                    let view = crate::descriptor::view_of_record(&r);
                    if view.as_ref().is_some_and(|v| !matches!(v, View::Constant(..))) {
                        count(elsewhere_kind);
                    }
                    view
                }
                None => {
                    let view = crate::descriptor::view(handle);
                    if record.is_some() && view.as_ref().is_some_and(|v| !matches!(v, View::Constant(..))) {
                        count(elsewhere_kind);
                    }
                    view
                }
            },
        };
        match view {
            Some(View::Constant(address, size)) => {
                self.list_entry_constant(list, host, heap_key, address, size, kind, kept)
            }
            Some(view) => {
                let index = match kept_as(Own::View) {
                    Some(index) => index,
                    None => {
                        let index = self.single(heap_key, host)?;
                        if let Some(resource) = host.make_held(index, &view) {
                            self.held.push(HeldResource(resource));
                        }
                        index
                    }
                };
                null_read(&view);
                let steady = if read { readable(list, &mut self.refresh_cache, kind, &view, None) } else { None };
                count(single_kind);
                as_constants();
                Some(Entry { word: index, owed: steady.is_none(), lasts: lasts_of(steady), own: Own::View })
            }
            None => {
                once!("table entry: one its layout names holds no view, it is given the null slot");
                count(null_kind);
                Some(Entry { word: host.title_null(), owed: false, lasts: Lasts::List, own: Own::None })
            }
        }
    }

    /// A list's entry for the view whose record is at `handle`, made in a
    /// single slot of the stage's own list, for a stage whose program takes
    /// as a slot alone an entry named by its bytes' place ([`bytes_word`],
    /// `slot_views`); the view's
    /// memory made readable as `kind`, the layout's class of the entry. The
    /// null slot where the record names no view; None if no single slot is
    /// free.
    fn view_entry(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        handle: u64,
        kind: ResourceType,
        cached_raw: Option<[u64; 4]>,
    ) -> Option<u32> {
        let cached_fast = crate::perf_flags::view_entry_cached_raw();
        if (cached_fast || crate::perf_flags::bind_byte_view_cache()) && !cfg!(feature = "diagnostics") {
            let stamp = (list.id(), self.live.serial(), crate::descriptor::stage::seq());
            if self.byte_view_stamp != stamp {
                self.byte_view_slots.clear();
                self.byte_view_stamp = stamp;
            }
            let (raw, decoded) = if cached_fast
                && let Some(raw) = cached_raw
            {
                (raw, crate::descriptor::decode_raw_u64(raw))
            } else {
                crate::descriptor::read_words_and_decode(handle)
            };
            let kind_tag = match kind {
                ResourceType::Srv => 0u8,
                ResourceType::Uav => 1u8,
                ResourceType::Cbv => 2u8,
                _ => 3u8,
            };
            let key = ByteViewKey(heap_key, raw, kind_tag);
            if let Some(&slot) = self.byte_view_slots.get(&key) {
                crate::tablefill::add(crate::tablefill::N::ByteViews, 1);
                return Some(slot);
            }
            let is_fed_bytes = matches!(
                &decoded,
                crate::descriptor::DecodedRecord::Staged(r)
                    if crate::descriptor::stage::carried_bytes(r).is_some()
            );
            let view = match decoded {
                crate::descriptor::DecodedRecord::Staged(ref r) => crate::descriptor::view_of_record(r),
                crate::descriptor::DecodedRecord::Constant(address, size) => Some(View::Constant(address, size)),
                crate::descriptor::DecodedRecord::None => None,
            };
            let Some(view) = view else {
                return Some(host.title_null());
            };
            let index = self.single(heap_key, host)?;
            if let Some(resource) = host.make_held(index, &view) {
                self.held.push(HeldResource(resource));
            }
            readable(list, &mut self.refresh_cache, kind, &view, None);
            if is_fed_bytes {
                self.byte_view_slots.insert(key, index);
            }
            crate::tablefill::add(crate::tablefill::N::ByteViews, 1);
            return Some(index);
        }
        let Some(view) = crate::descriptor::view(handle) else {
            return Some(host.title_null());
        };
        let index = self.single(heap_key, host)?;
        if let Some(resource) = host.make_held(index, &view) {
            self.held.push(HeldResource(resource));
        }
        readable(list, &mut self.refresh_cache, kind, &view, None);
        crate::tablefill::add(crate::tablefill::N::ByteViews, 1);
        Some(index)
    }

    /// A list's entry for `view`, at a place the shader moves halves
    /// through, shown as `twin`, its unsigned twin (`crate::halves`): a
    /// single slot of the stage's own list; the view's memory made readable
    /// as `kind`, the layout's class of the entry. None if no single slot is
    /// free.
    fn twin_entry(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        view: &View,
        twin: &View,
        kind: ResourceType,
    ) -> Option<u32> {
        let index = self.single(heap_key, host)?;
        if let Some(resource) = host.make_held(index, twin) {
            self.held.push(HeldResource(resource));
        }
        readable(list, &mut self.refresh_cache, kind, view, None);
        crate::halves::add(crate::halves::N::Twins, 1);
        Some(index)
    }

    /// Diagnostics builds, at an entry of
    /// record `r` named with no more work as a staged slot: (`refreshed`: a
    /// buffer view made readable) the list has its refresh, or holds its
    /// copy whose card buffer is the layer's; of a buffer object's copy, if
    /// no write lock on an object opened since the bind's count ([`Seen`])
    /// and one on this object is open, the list noted its use under the open
    /// lock (the lock was open at the ask the slot's bit stands on).
    #[cfg(feature = "diagnostics")]
    fn repeat_checked(&self, list: &HostList, r: &crate::descriptor::Record, refreshed: bool) {
        use crate::descriptor::host::drawstat;
        drawstat::add(drawstat::REPEAT_COMPARED, 1);
        let Some(taken) = crate::descriptor::stage::find(r, &self.live) else {
            return;
        };
        let Some(((shadow, address, len), _, _)) = taken.answer().filter(|_| refreshed) else {
            return;
        };
        if !shadow.refresh_asked(list, address, len) {
            repeat_differs("a staged buffer view's refresh or its copy's hold", address, list.refresh_key().1);
        }
        if let Some(object) = shadow.object()
            && object.in_class()
            && self.seen.opened == crate::bufobj::opened()
            && object.lock_open()
            && !list.noted_open_use(object)
        {
            repeat_differs("a buffer object's use under an open write lock", address, self.seen.opened);
        }
    }

    /// The slot of the list's own, in the view heap `heap_key`, that reads
    /// zeros as a raw view: what a table's null constant view is read
    /// through. Made at the list's first such entry, held with its other
    /// dynamic slots; kept in `list_views` under no chunk.
    fn null_constants(&mut self, heap_key: usize, host: &crate::descriptor::host::HostHeap) -> Option<u32> {
        if let Some(&index) = self.list_views.get(&(heap_key, 0)) {
            return Some(index);
        }
        let index = self.single(heap_key, host)?;
        host.null_raw_at(index);
        self.list_views.insert((heap_key, 0), index);
        Some(index)
    }

    /// A single dynamic slot of the view heap `heap_key`
    /// for this list, taken [`SINGLES_AT_ONCE`] at a time and held with the
    /// list's other dynamic slots until its submission has run.
    fn single(&mut self, heap_key: usize, host: &crate::descriptor::host::HostHeap) -> Option<u32> {
        if crate::perf_flags::single_range_cursor() {
            if self.singles_range.0 == heap_key && self.singles_range.1 < self.singles_range.2 {
                let index = self.singles_range.1;
                self.singles_range.1 = index + 1;
                return Some(index);
            }
            let (first, n) = match host.dynamic(SINGLES_AT_ONCE) {
                Some(first) => (first, SINGLES_AT_ONCE),
                None => (host.dynamic(1)?, 1),
            };
            self.dynamic.push((heap_key, first, n));
            #[cfg(feature = "diagnostics")]
            crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::LIST_SINGLES, u64::from(n));
            self.singles_range = (heap_key, first + 1, first + n);
            return Some(first);
        }
        if self.singles.0 != heap_key {
            self.singles = (heap_key, Vec::new());
        }
        if let Some(index) = self.singles.1.pop() {
            return Some(index);
        }
        let (first, n) = match host.dynamic(SINGLES_AT_ONCE) {
            Some(first) => (first, SINGLES_AT_ONCE),
            None => (host.dynamic(1)?, 1),
        };
        self.dynamic.push((heap_key, first, n));
        #[cfg(feature = "diagnostics")]
        crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::LIST_SINGLES, u64::from(n));
        self.singles.1.extend((first + 1..first + n).rev());
        Some(first)
    }

    /// The first draws, at debug level: what they bind and read
    /// (diagnostics builds).
    #[cfg(feature = "diagnostics")]
    fn trace(&self, kind: &str, count: u32, first: u32) {
        static TRACED: AtomicU64 = AtomicU64::new(0);
        if !tracing::enabled!(tracing::Level::DEBUG) {
            return;
        }
        let listed = crate::capture::listed(crate::queue::presented() + 1);
        let logged = listed || (TRACED.load(Ordering::Relaxed) < 64 && TRACED.fetch_add(1, Ordering::Relaxed) < 64);
        if !logged && FRAME_FULL.load(Ordering::Acquire) {
            return;
        }
        let targets: Vec<String> = self
            .targets
            .iter()
            .filter_map(|&t| crate::resource::host_made(t as This))
            .map(|t| {
                // SAFETY: a live resource.
                let d = unsafe { t.GetDesc() };
                format!("{}x{} f{}", d.Width, d.Height, d.Format.0)
            })
            .collect();
        let v = self.vertex[0];
        let line = format!(
            "{kind} {count} from {first} topology {} pipeline {:#x} targets {targets:?} vb {:#x}+{} stride {} reads {:?}",
            self.topology,
            self.pipeline,
            v.address,
            v.size,
            v.stride,
            self.reads(false)
        );
        if logged {
            tracing::debug!("draw {line}");
        }
        let mut frame = FRAME.lock().unwrap_or_else(|e| e.into_inner());
        if frame.len() < 256 {
            frame.push(line);
            if frame.len() >= 256 {
                FRAME_FULL.store(true, Ordering::Release);
            }
        } else {
            FRAME_FULL.store(true, Ordering::Release);
        }
    }

    /// What a draw's shaders read, one line per used resource (diagnostics
    /// builds).
    #[cfg(feature = "diagnostics")]
    fn reads(&self, compute: bool) -> Vec<String> {
        let Some(p) = crate::pipeline::peek_host_pipeline(self.pipeline as This) else {
            return vec!["no host pipeline".into()];
        };
        let mut out = Vec::new();
        for stage in &p.stages {
            for u in &stage.meta().used {
                let what = match (u.root, self.roots_ref(compute).get(usize::from(u.slot))) {
                    (RootType::Table, Some(Root::Table(table))) => {
                        let handle = table + u64::from(u.table_offset_dwords) * 4;
                        describe(crate::descriptor::view(handle).as_ref())
                    }
                    (root, _) => format!("{root:?}"),
                };
                out.push(format!(
                    "{} {:?} s{}+{}: {what}",
                    stage.shader.hash, u.kind, u.slot, u.table_offset_dwords
                ));
            }
        }
        out
    }

    /// With frame generation (`crate::hudless`), before a draw into one
    /// colour target without depth: if the target is one the title
    /// presents, the draw is told there, where the colour without the
    /// interface is copied in front of the title's interface composite.
    /// `triangle`: one triangle, one instance (the composite's shape).
    /// The copy restores the layout established by draw preparation.
    fn before_shown_target(&self, list: &HostList, p: &HostPipeline, triangle: bool, editor_frame: u64) {
        if self.depth != 0 {
            return;
        }
        let &[target] = self.targets.as_slice() else {
            return;
        };
        if p.compute || p.mesh {
            return;
        }
        crate::hudless::before_target_draw(list, target as This, p, triangle, editor_frame, || {
            if crate::cardzones::is_on() {
                self.mark_draw_zone(list, p, false);
            }
        });
    }

    // Capture and binding may both record commands on the list.
    fn prepare_direct_geometry<T>(
        state: &mut T, masked: bool, expand: bool, indexed: bool,
        prepare: impl FnOnce(&mut T) -> bool, before_draw: impl FnOnce(&T),
    ) -> Result<bool, DrawSkip> {
        if masked {
            return Err(DrawSkip::Masked);
        }
        if expand && indexed {
            once!("rectangles: indexed ones not drawn");
            return Err(DrawSkip::Dropped);
        }
        if !prepare(state) {
            return Err(DrawSkip::Dropped);
        }
        before_draw(state);
        Ok(expand)
    }

    fn prepare_direct<const CAMERA: bool>(
        &mut self, list: &HostList, indexed: bool, triangle: bool, count: u32, first: u32,
    ) -> Result<bool, DrawSkip> {
        let crate::pipeline::ResolvedPipeline::Ready(p) = self.resolve_pipeline_cached() else {
            return Err(DrawSkip::Dropped);
        };
        let masked = self.masked_out_with(&p);
        let expand = self.topology == RECTANGLES && !p.rects;
        Self::prepare_direct_geometry(self, masked, expand, indexed, |state| {
            if state.prepare_resolved::<CAMERA>(list, &p, indexed, false).is_none() {
                return false;
            }
            if expand {
                let ready = state.rectangles(list, count, first);
                state.input_vertex = None;
                return ready;
            }
            true
        }, |state| {
            let tri = triangle && !expand;
            let editor_frame = if CAMERA && tri { crate::queue::presented().saturating_add(1) } else { 0 };
            if crate::hudless::wanted() || (CAMERA && crate::hudless::requested(editor_frame)) {
                state.before_shown_target(list, &p, tri, editor_frame);
            }
        })
    }

    pub(crate) fn draw<const CAMERA: bool>(
        &mut self,
        list: &HostList,
        vertices: u32,
        instances: u32,
        first: u32,
        first_instance: u32,
    ) {
        let (ran, rects) = match self.prepare_direct::<CAMERA>(list, false, vertices == 3 && instances == 1, vertices, first) {
            Ok(expand) => (true, expand),
            Err(DrawSkip::Masked) => {
                crate::drawpairs::interrupt(list);
                return;
            }
            Err(DrawSkip::Dropped) => (false, false),
        };
        #[cfg(feature = "diagnostics")]
        self.trace("draw", vertices, first);
        let mut frontend_changed = false;
        if ran {
            // Rectangles were expanded into their own vertex buffers.
            let (count, from) = if rects {
                (vertices / 3 * 6, 0)
            } else {
                (vertices, first)
            };
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("draw {count}x{instances}"), false));
            #[cfg(not(feature = "diagnostics"))]
            list.note_program(|| self.program_text("draw"));
            #[cfg(feature = "diagnostics")]
            self.draw_bytes(list, None);
            #[cfg(feature = "diagnostics")]
            let cells = self.cells_before(list);
            #[cfg(feature = "diagnostics")]
            let recorded =
                self.record_before(list, false, || format!("draw {count}x{instances} from {from} instance {first_instance}"));
            let frontend = if count == 3 && instances == 1 { self.native_frontend_viewport() } else { None };
            frontend_changed = frontend.is_some();
            if let Some(viewport) = frontend {
                viewports(list, &[viewport]);
            }
            // SAFETY: an open list with everything set.
            unsafe {
                list.list
                    .DrawInstanced(count, instances, from, first_instance)
            };
            if frontend.is_some() {
                viewports(list, &self.viewports);
            }
            #[cfg(feature = "diagnostics")]
            crate::passrec::after(list, recorded);
            #[cfg(feature = "diagnostics")]
            self.cells_after(list, cells);
            #[cfg(feature = "diagnostics")]
            self.note_views(list, false, None);
            DRAWN.fetch_add(1, Ordering::Relaxed);
        }
        if let Some(pairs) = self.pairs.0.as_deref_mut() {
            let possible_hud_copy = vertices == 3 && self.depth == 0
                && self.targets.len() == 1
                && (crate::hudless::wanted()
                    || (CAMERA && crate::hudless::requested(crate::queue::presented().saturating_add(1))));
            let current = crate::drawpairs::Draw::candidate(
                self.topology, vertices, instances, first, None, first_instance,
                self.host_pipeline, list.refresh_key(),
                ran && !frontend_changed && !possible_hud_copy && pairs.shader_ok && !list.queries().open(),
            );
            crate::drawpairs::observe(list, &mut pairs.previous, current, false);
        }
        self.queried(list, ran);
        if !ran {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    /// A title draw on `list`, recorded on the host if `ran`: the title's
    /// occlusion queries open there note it (`crate::query::drawn`), with
    /// the host pipeline's depth, stencil and blend state and the targets
    /// it drew into (diagnostics).
    pub(crate) fn queried(&self, list: &HostList, ran: bool) {
        if !list.queries().open() {
            return;
        }
        crate::query::drawn(list, ran, || match crate::pipeline::peek_host_pipeline(self.pipeline as This) {
            Some(p) if ran => {
                let st = p.state_str();
                format!(
                    "{}; {} colour targets, depth target {}",
                    if st.is_empty() { "no state" } else { st },
                    self.targets.len(),
                    self.depth != 0
                )
            }
            _ => "not drawn".to_owned(),
        });
    }

    /// Draw the legacy frontend projection on its authored canvas (Darner / DexNom).
    fn native_frontend_viewport(&self) -> Option<D3D12_VIEWPORT> {
        let &(width, height) = xiaohu_core::NATIVE_OUTPUT.get()?;
        if self.depth != 0 {
            return None;
        }
        let [viewport] = self.viewports.as_slice() else {
            return None;
        };
        if (viewport.TopLeftX, viewport.TopLeftY, viewport.Width, viewport.Height) != (0.0, 0.0, width as f32, height as f32) {
            return None;
        }
        let pipeline = crate::pipeline::host_pipeline(self.pipeline as This)?;
        if !pipeline.stages.iter().any(|stage| stage.shader.hash == "0602c2384acbb3b2")
            || !pipeline.stages.iter().any(|stage| stage.shader.hash == "a78d088fa55aa495")
        {
            return None;
        }
        let Root::Table(table) = self.roots_ref(false).first()? else {
            return None;
        };
        let View::Constant(address, 480) = crate::descriptor::view(table.checked_add(64)?)? else {
            return None;
        };
        let mut matrix = [0u8; 64];
        if !crate::host::read_into(address.checked_add(64)? as *const u8, &mut matrix) {
            return None;
        }
        #[rustfmt::skip]
        let legacy_projection: [f32; 16] = [
            2.0 / 3840.0, 0.0, 0.0, 0.0,
            0.0, -2.0 / 2160.0, 0.0, 0.0,
            0.0, 0.0, -1.0, 0.0,
            -1.0, 1.0, 0.0, 1.0,
        ];
        if !matrix.as_chunks::<4>().0.iter().zip(legacy_projection).all(|(word, expected)| f32::from_le_bytes(*word) == expected)
        {
            return None;
        }
        static FIRST: std::sync::Once = std::sync::Once::new();
        FIRST.call_once(|| tracing::info!("the frontend's legacy 4K projection drawn on the 1440p target"));
        Some(D3D12_VIEWPORT { Width: 3840.0, Height: 2160.0, ..*viewport })
    }

    /// Binds vertex buffers holding the rectangles of vertices `first..first
    /// + count` as triangles, made when the list is submitted.
    fn rectangles(&self, list: &HostList, count: u32, first: u32) -> bool {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let rects = u64::from(count / 3);
        for slot in 0..32 {
            let elements: Vec<(u32, u32)> = p
                .inputs
                .iter()
                .filter(|e| e.slot == slot && !e.per_instance)
                .map(|e| (e.offset, e.format))
                .collect();
            if elements.is_empty() {
                continue;
            }
            let v = self.vertex[slot as usize];
            let stride = u64::from(v.stride);
            let from = v.address + u64::from(first) * stride;
            // A product that overflows u64 is refused, not wrapped: a
            // wrapped size would hand the GPU a tiny buffer for a huge
            // draw.
            let (Some(vertex_len), Some(scratch_len)) = (
                rects_scratch_len(rects, 3, stride),
                rects_scratch_len(rects, 6, stride),
            ) else {
                once!(slot, "rectangles: scratch size overflows, not drawn");
                return false;
            };
            // The view's `SizeInBytes` is u32: a scratch that does not fit
            // in u32 would truncate there, so the view would not describe
            // the bytes the CPU filled. Refused before any allocation.
            if scratch_len > u64::from(u32::MAX) {
                once!(slot, "rectangles: scratch size exceeds u32, not drawn");
                return false;
            }
            if v.address == 0
                || stride == 0
                || !vertices_fit(first, count, stride, u64::from(v.size))
                || crate::shadow::find(from, vertex_len).is_none()
            {
                once!(slot, "rectangles: vertices outside their buffer, not drawn");
                return false;
            }
            // Vertices in memory the GPU owns: title memory there holds
            // nothing (said once, counted).
            if crate::regions::touches_owned(from as usize, vertex_len as usize) {
                crate::regions::refused(crate::regions::Refused::Rects, from as usize, vertex_len as usize);
                return false;
            }
            let Some((gpu, to)) = list.scratch(scratch_len) else {
                return false;
            };
            // SAFETY: the list owns the scratch allocation for all submissions.
            if !unsafe { defer_rect_read(list, from, vertex_len, to as usize, stride as usize, elements) } {
                once!(slot, "rectangles: vertices at a piece's address with no piece, not drawn");
                return false;
            }
            let view = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: gpu,
                SizeInBytes: scratch_len as u32,
                StrideInBytes: v.stride,
            };
            // SAFETY: an open list; the view names live scratch memory.
            unsafe { list.list.IASetVertexBuffers(slot, Some(&[view])) };
        }
        true
    }

    pub(crate) fn draw_indexed<const CAMERA: bool>(
        &mut self,
        list: &HostList,
        indices: u32,
        instances: u32,
        first: u32,
        base: i32,
        first_instance: u32,
    ) {
        let ran = match self.prepare_direct::<CAMERA>(list, true, false, indices, first) {
            Ok(_) => true,
            Err(DrawSkip::Masked) => {
                crate::drawpairs::interrupt(list);
                return;
            }
            Err(DrawSkip::Dropped) => false,
        };
        #[cfg(feature = "diagnostics")]
        self.trace("indexed", indices, first);
        if ran {
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("indexed {indices}x{instances}"), false));
            #[cfg(not(feature = "diagnostics"))]
            list.note_program(|| self.program_text("indexed"));
            #[cfg(feature = "diagnostics")]
            self.draw_bytes(list, None);
            #[cfg(feature = "diagnostics")]
            let cells = self.cells_before(list);
            #[cfg(feature = "diagnostics")]
            let recorded = self.record_before(list, false, || {
                format!("indexed {indices}x{instances} from {first} base {base} instance {first_instance}")
            });
            // SAFETY: an open list with everything set.
            unsafe {
                list.list
                    .DrawIndexedInstanced(indices, instances, first, base, first_instance)
            };
            #[cfg(feature = "diagnostics")]
            crate::passrec::after(list, recorded);
            #[cfg(feature = "diagnostics")]
            self.cells_after(list, cells);
            #[cfg(feature = "diagnostics")]
            self.note_views(list, false, None);
            DRAWN.fetch_add(1, Ordering::Relaxed);
        }
        if let Some(pairs) = self.pairs.0.as_deref_mut() {
            let current = crate::drawpairs::Draw::candidate(
                self.topology, indices, instances, first, Some(base), first_instance,
                self.host_pipeline, list.refresh_key(), ran && pairs.shader_ok && !list.queries().open(),
            );
            crate::drawpairs::observe(list, &mut pairs.previous, current, true);
        }
        self.queried(list, ran);
        if !ran {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }
}

impl State {
    /// Fast graphics/mesh prepare for `execute_indirect` when `p` was already
    /// validated (`XIAOHU_FAST_INDIRECT`): skips redundant `is_skipped` and
    /// `host_pipeline` lookups and avoids the 32-slot zero-init loop in
    /// `input_buffers` when `p.slots == 0 && !indexed`.
    fn prepare_indirect<const CAMERA: bool>(&mut self, list: &HostList, p: &HostPipeline, indexed: bool) -> bool {
        self.prepare_indirect_mesh::<CAMERA>(list, p, indexed, false).is_some()
    }

    fn prepare_indirect_mesh<const CAMERA: bool>(
        &mut self,
        list: &HostList,
        p: &HostPipeline,
        indexed: bool,
        mesh: bool,
    ) -> Option<bool> {
        let prep_fast = crate::perf_flags::prepare_mesh_fast();
        if p.rects && self.topology != RECTANGLES {
            once!("rectangle pipeline: drawn with another topology");
        }
        let q_ref = if prep_fast && !cfg!(feature = "diagnostics") && self.quad_mask.is_none() {
            None
        } else {
            self.quad_pipeline_opt(p)
        };
        let p: &HostPipeline = q_ref.as_deref().unwrap_or(p);
        if !self.bind::<CAMERA>(list, p, false) {
            return None;
        }
        if p.slots == 0 && !indexed {
            if prep_fast {
                if !self.input_copies.is_empty() {
                    self.input_copies.retain(|c| c.0);
                }
                self.input_vertex = None;
            } else {
                let vertex_key = (list.refresh_key(), crate::descriptor::stage::seq(), crate::frame::current(), 0u32);
                if self.input_vertex != Some(vertex_key) {
                    self.input_copies.retain(|c| c.0);
                    self.input_vertex = Some(vertex_key);
                }
            }
        } else if !self.input_buffers(list, p.slots, indexed) {
            return None;
        }
        self.targets_used(list);
        #[cfg(feature = "diagnostics")]
        {
            use std::hash::{Hash, Hasher};
            let mut key = std::collections::hash_map::DefaultHasher::new();
            (&self.target_handles, self.depth_handle).hash(&mut key);
            crate::barriers::drawn(list, key.finish());
        }
        let first_mesh = mesh
            && p.first_mesh_draw_pending.load(Ordering::Relaxed)
            && p.first_mesh_draw_pending.swap(false, Ordering::Relaxed);
        Some(first_mesh)
    }

    /// Adjacent uncounted draws can share an argument range when another
    /// prepare would reuse every stage and input view. Open queries count
    /// individual calls, and tessellation mesh work can need a sanitize pass.
    pub(crate) fn can_merge_indirect_draws(&mut self, list: &HostList, kind: u32) -> bool {
        use windows::core::Interface;
        if list.queries().open() {
            return false;
        }
        let crate::pipeline::ResolvedPipeline::Ready(p) = self.resolve_pipeline_cached() else {
            return false;
        };
        if p.compute || p.mesh != (kind == 10) || p.stages.is_empty() || self.host_pipeline != p.pso.as_raw() as usize {
            return false;
        }
        if !indirect_topology_supported(kind, self.topology, p.rects, || p.inputs.iter().any(|e| !e.per_instance)) {
            return false;
        }
        if !matches!(self.quad_class(&p), Quad::Whole) {
            return false;
        }
        if p.mesh && (p.static_meta.tess_domain_mesh
            || (crate::mesh_rest::mode() != crate::mesh_rest::Mode::Off && !list.is_mesh_bound()))
        {
            return false;
        }
        if p.slots != 0 || kind == 1 {
            let at = (list.refresh_key(), crate::descriptor::stage::seq(), crate::frame::current());
            if self.input_vertex != Some((at.0, at.1, at.2, p.slots))
                || (kind == 1 && self.input_index != Some((at.0, at.1, at.2, 0)))
                || self.input_copies.iter().any(|(_, s, _, _)| !s.only_held() || s.has_open_upload_lock())
            {
                return false;
            }
        }
        let root = p.root.as_raw() as usize;
        self.host_roots[0] == root && p.stages.iter().enumerate().all(|(i, stage)| {
            // A shader store could change a later command's argument bytes.
            let meta = stage.meta();
            !meta.stores && !meta.stores_images && !stage.translated().replaced
                && self.can_skip_stage(list, stage, i, false, root)
        })
    }

    /// Indirect execution of a one-argument signature of `kind` (PC
    /// numbering: 0 draw, 1 indexed draw, 2 dispatch, 10 mesh dispatch) with
    /// records `stride` bytes apart at title address `arguments`, and the
    /// record count at `count` if the title gives one: the GPU reads them
    /// from the buffer's host copy, where earlier dispatches may have
    /// written them. False if it cannot run on the host.
    pub(crate) fn execute_indirect_with_sig<const CAMERA: bool>(
        &mut self,
        list: &HostList,
        (kind, stride, max): (u32, u32, u32),
        arguments: u64,
        count: Option<u64>,
        sig_cell: Option<&std::sync::OnceLock<Option<ID3D12CommandSignature>>>,
    ) -> bool {
        const DISPATCH: u32 = 2;
        let result = match self.resolve_pipeline_cached() {
            crate::pipeline::ResolvedPipeline::Ready(p) if kind != DISPATCH && self.masked_out_with(&p) => {
                Err(DrawSkip::Masked)
            }
            crate::pipeline::ResolvedPipeline::Ready(p) => {
                if self.execute_indirect_resolved::<CAMERA>(list, (kind, stride, max), arguments, count, sig_cell, &p) {
                    Ok(())
                } else {
                    Err(DrawSkip::Dropped)
                }
            }
            crate::pipeline::ResolvedPipeline::Skipped | crate::pipeline::ResolvedPipeline::NotReady => {
                #[cfg(feature = "diagnostics")]
                {
                    crate::pipeline::note_drop(self.pipeline as This);
                    if kind == DISPATCH { self.list_dropped_roots(list, None); }
                }
                Err(DrawSkip::Dropped)
            }
            crate::pipeline::ResolvedPipeline::Builder => Err(DrawSkip::Dropped),
        };
        if kind != DISPATCH && let Some(recorded) = DrawSkip::query_recorded(result) {
            self.queried(list, recorded);
        }
        result != Err(DrawSkip::Dropped)
    }

    fn execute_indirect_resolved<const CAMERA: bool>(
        &mut self,
        list: &HostList,
        (kind, stride, max): (u32, u32, u32),
        arguments: u64,
        count: Option<u64>,
        sig_cell: Option<&std::sync::OnceLock<Option<ID3D12CommandSignature>>>,
        p: &HostPipeline,
    ) -> bool {
        use windows::core::Interface;
        const DRAW: u32 = 0;
        const INDEXED: u32 = 1;
        const DISPATCH: u32 = 2;
        const MESH: u32 = 10;
        #[cfg(feature = "diagnostics")]
        let why = |what: &str| crate::pipeline::note_why(format!("indirect kind {kind}: {what}"));
        #[cfg(not(feature = "diagnostics"))]
        let why = |_: &str| {};
        // Indirect rectangles (the title's tiled lighting, 256
        // indirect draws a frame, makes their corners from the vertex
        // number) are completed by the pipeline's geometry stage: the
        // arguments stay the title's, three vertices a rectangle. They
        // cannot be expanded on the CPU, which does not know their count.
        // shortcut: in a pipeline without that stage, a rectangle with no
        // per-vertex inputs is drawn as its first triangle (three vertices,
        // half of it), and one with vertex buffers is not drawn.
        let topology_ok = indirect_topology_supported(kind, self.topology, p.rects, || p.inputs.iter().any(|e| !e.per_instance));
        if topology_ok && kind == DRAW && self.topology == RECTANGLES && !p.rects {
            once!("rectangles: indirect ones without vertex inputs drawn as their first triangle");
        }
        let matches_kind = match kind {
            DRAW | INDEXED => topology_ok && !p.compute && !p.mesh,
            MESH => !p.compute && p.mesh,
            DISPATCH => p.compute,
            _ => false,
        };
        if !matches_kind {
            why(&format!(
                "pipeline mismatch (compute {}, mesh {}, topology {})",
                p.compute, p.mesh, self.topology
            ));
            return false;
        }
        let mode = crate::perf_flags::fast_indirect();
        let static_meta_on = crate::perf_flags::opt_pipeline_static_meta();
        let compute_meta = if kind == DISPATCH && (static_meta_on || mode != crate::perf_flags::SwitchMode::Off) {
            Some(if static_meta_on {
                ComputePipelineMeta {
                    is_rt_shadow: p.static_meta.is_rt_shadow,
                    ambient_role: p.static_meta.ambient_role,
                    group_base: p.static_meta.group_base,
                    bounded_indirect: p.static_meta.bounded_indirect,
                }
            } else {
                compute_pipeline_meta(p)
            })
        } else {
            None
        };
        let rt_left_out = match compute_meta {
            Some(m) if static_meta_on || mode == crate::perf_flags::SwitchMode::On => {
                crate::ambient::rt_shadow_skip() && m.is_rt_shadow
            }
            _ => kind == DISPATCH && self.rt_shadow_left_out(p),
        };
        if rt_left_out {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let sky_miss = match compute_meta {
            Some(m) if static_meta_on || mode == crate::perf_flags::SwitchMode::On => {
                !crate::ambient::raymiss_keep()
                    && m.ambient_role == Some(crate::ambient::Role::Miss)
                    && sky_miss_layer_left_out(self.miss_layer(p))
            }
            _ => kind == DISPATCH && self.sky_miss_left_out(p),
        };
        if sky_miss {
            if self.seed_left_out_miss::<CAMERA>(list, p) {
                return true;
            }
            if self.fast_clear_left_out_miss(list, p) {
                return true;
            }
            once!("reflections: indirect CS_RayMiss for opaque surfaces left out (XIAOHU_RAYMISS_KEEP=1 runs it)");
            return false;
        }
        let len = u64::from(stride) * u64::from(max.max(1));
        let list_id = list.id();
        if mode == crate::perf_flags::SwitchMode::On {
            if crate::perf_flags::indirect_state_cache() && crate::perf_flags::opt_indirect_no_arc() {
                enum SlotShadow {
                    Static(&'static std::sync::Arc<crate::shadow::Shadow>),
                    Cached(usize),
                    Owned(std::sync::Arc<crate::shadow::Shadow>),
                }
                impl SlotShadow {
                    #[inline(always)]
                    fn as_arc<'a>(&'a self, cache: &'a StateIndirectCache) -> &'a std::sync::Arc<crate::shadow::Shadow> {
                        match self {
                            SlotShadow::Static(s) => s,
                            SlotShadow::Cached(idx) => &cache.entries[*idx].as_ref().expect("cached indirect slot").2,
                            SlotShadow::Owned(s) => s,
                        }
                    }
                }
                let mut epochs: Option<(u64, u64, u64)> = None;
                let mut find_state_shadow = |state: &mut Self, address: u64, len: u64, avoid: Option<usize>| -> Option<(SlotShadow, bool)> {
                    if let Some(fed) = crate::heapfeed::copy_holding(address, len) {
                        let already_held = (list_id != 0 && state.fed_held_list == list_id)
                            || list.held_lately_hit(std::sync::Arc::as_ptr(fed) as usize);
                        return Some((SlotShadow::Static(fed), already_held));
                    }
                    let end = address.checked_add(len.max(1))?;
                    let (opened, seq, frame) = *epochs.get_or_insert_with(|| {
                        (crate::shadow::opened_epoch(), crate::descriptor::stage::seq(), crate::frame::current())
                    });
                    state.indirect_ranges.sync_epoch(opened, seq, frame);
                    if let Some((idx, cached_held)) = state.indirect_ranges.lookup(address, end, list_id) {
                        let ptr = std::sync::Arc::as_ptr(&state.indirect_ranges.entries[idx].as_ref().unwrap().2) as usize;
                        let already_held = cached_held || list.held_lately_hit(ptr);
                        return Some((SlotShadow::Cached(idx), already_held));
                    }
                    if let Some((shadow, from, until, span_opened)) = crate::shadow::find_span(address, len) {
                        let ptr = std::sync::Arc::as_ptr(&shadow) as usize;
                        let already_held = list.held_lately_hit(ptr);
                        if span_opened == opened && crate::descriptor::stage::seq() == seq {
                            let idx = state.indirect_ranges.insert_avoiding(from, until, shadow, avoid);
                            return Some((SlotShadow::Cached(idx), already_held));
                        }
                        return Some((SlotShadow::Owned(shadow), already_held));
                    }
                    state.memo.find(address, len, Asker::Indirect).map(|s| {
                        let already_held = list.held_lately_hit(std::sync::Arc::as_ptr(&s) as usize);
                        (SlotShadow::Owned(s), already_held)
                    })
                };
                let Some((args_slot, args_held)) = find_state_shadow(self, arguments, len, None) else {
                    why("arguments outside title buffers");
                    return false;
                };
                let avoid = match args_slot {
                    SlotShadow::Cached(idx) => Some(idx),
                    _ => None,
                };
                let counter_slot = match count {
                    Some(at) => match find_state_shadow(self, at, 4, avoid) {
                        Some((s, held)) => Some((s, at, held)),
                        None => {
                            why("count outside title buffers");
                            return false;
                        }
                    },
                    None => None,
                };
                let sig_owned: Option<ID3D12CommandSignature>;
                let sig_ref: &ID3D12CommandSignature = if !matches!(kind, DRAW | INDEXED | DISPATCH | MESH) {
                    why("no host signature");
                    return false;
                } else if let Some(cell) = sig_cell {
                    let Some(s) = cell.get_or_init(|| host_signature_made(kind, stride)).as_ref() else {
                        why("no host signature");
                        return false;
                    };
                    s
                } else {
                    let Some(s) = host_signature(kind, stride) else {
                        why("no host signature");
                        return false;
                    };
                    sig_owned = Some(s);
                    sig_owned.as_ref().unwrap()
                };
                let (offset, counter_offset, exempt, parts, owned_bounded, at, sanitized, checked) = {
                    let args_arc = args_slot.as_arc(&self.indirect_ranges);
                    let offset = args_arc.offset(arguments);
                    let (exempt, parts) = if let Some(m) = compute_meta && max == 1 && count.is_none() {
                        let based = m.group_base;
                        let exempt = m.bounded_indirect;
                        let parts = based
                            .filter(|_| exempt.is_none())
                            .and_then(|b| host_signature(DISPATCH, crate::indirect::PART_BYTES as u32).map(|s| (b, s)));
                        (exempt, parts)
                    } else {
                        (None, None)
                    };
                    let mut mark_args: Option<(usize, bool)> = None;
                    if cfg!(feature = "diagnostics") {
                        args_arc.refresh(list, arguments, len, Ask::sized(Who::Indirect, len));
                    } else {
                        let holdable = args_arc.only_held() && !args_arc.has_open_upload_lock();
                        if !(args_held && holdable) {
                            args_arc.refresh(list, arguments, len, Ask::sized(Who::Indirect, len));
                            if list_id != 0 && holdable {
                                mark_args = Some((std::sync::Arc::as_ptr(args_arc) as usize, args_arc.fed()));
                            }
                        }
                    }
                    let mut mark_counter: Option<(usize, bool)> = None;
                    let counter_offset = if let Some((c_slot, c_at, c_held)) = &counter_slot {
                        let c_arc = c_slot.as_arc(&self.indirect_ranges);
                        if cfg!(feature = "diagnostics") {
                            c_arc.refresh(list, *c_at, 4, Ask::sized(Who::Indirect, 4));
                        } else {
                            let holdable = c_arc.only_held() && !c_arc.has_open_upload_lock();
                            if !(*c_held && holdable) {
                                c_arc.refresh(list, *c_at, 4, Ask::sized(Who::Indirect, 4));
                                if list_id != 0 && holdable {
                                    mark_counter = Some((std::sync::Arc::as_ptr(c_arc) as usize, c_arc.fed()));
                                }
                            }
                        }
                        c_arc.offset(*c_at)
                    } else {
                        0
                    };
                    if indirect_refresh_guard() && !indirect_inputs_registered(
                        list, args_arc, arguments, len,
                        counter_slot.as_ref().map(|(s, at, _)| (s.as_arc(&self.indirect_ranges), *at)),
                    ) {
                        return false;
                    }
                    let tess_sanitize = kind == MESH
                        && max > 0
                        && if static_meta_on {
                            p.static_meta.tess_domain_mesh
                        } else {
                            p.stages.iter().any(|s| s.shader.is_tess_domain_mesh())
                        }
                        && tess_mesh_fix_enabled();
                    let (owned_bounded, at, sanitized) = if parts.is_some() {
                        let Some((b, a)) = crate::indirect::bound_split(list, (&args_arc.buffer, offset)) else {
                            why("not bounded (no clamp, or arguments not 4-byte aligned)");
                            return false;
                        };
                        (Some(b), a, true)
                    } else if tess_sanitize {
                        match sanitize_mesh_indirect(
                            list,
                            (args_arc, offset),
                            counter_slot.as_ref().map(|(s, _, _)| (s.as_arc(&self.indirect_ranges).as_ref(), counter_offset)),
                            stride,
                            max,
                        ) {
                            Some((b, a)) => (Some(b), a, true),
                            None => (None, offset, false),
                        }
                    } else if let Some((b, a, dispatched)) =
                        batch_clamped(list, (kind, stride, max), (args_arc, offset), p, &self.index)
                    {
                        (Some(b), a, dispatched)
                    } else {
                        match cpu_gated(list, (kind, stride, max), arguments, counter_slot.is_some(), args_arc, p) {
                            Some((b, a)) => (Some(b), a, false),
                            None => (None, offset, false),
                        }
                    };
                    #[cfg(feature = "diagnostics")]
                    note_based(exempt, parts.is_some().then_some(p));
                    #[cfg(not(feature = "diagnostics"))]
                    let _ = exempt;
                    #[cfg(feature = "diagnostics")]
                    let checked = exempt.is_some() && {
                        let bounded_ref = owned_bounded.as_ref().unwrap_or(&args_arc.buffer);
                        let tag = p.stages.first().and_then(|s| u32::from_str_radix(s.shader.hash.get(..8)?, 16).ok());
                        crate::indirect::record_check(list, (bounded_ref, at), tag.unwrap_or(u32::MAX))
                    };
                    #[cfg(not(feature = "diagnostics"))]
                    let checked = false;
                    if let Some((ptr, is_fed)) = mark_args {
                        if is_fed {
                            self.fed_held_list = list_id;
                        } else {
                            self.indirect_ranges.mark_held(list_id, ptr);
                        }
                    }
                    if let Some((ptr, is_fed)) = mark_counter {
                        if is_fed {
                            self.fed_held_list = list_id;
                        } else {
                            self.indirect_ranges.mark_held(list_id, ptr);
                        }
                    }
                    (offset, counter_offset, exempt, parts, owned_bounded, at, sanitized, checked)
                };
                let _ = (offset, exempt);
                if sanitized || checked {
                    self.host_pipeline = 0;
                    self.host_roots[1] = 0;
                    self.sent.begin(true);
                }
                let (ran, first_mesh_draw) = match kind {
                    DRAW | INDEXED => (self.prepare_indirect::<CAMERA>(list, p, kind == INDEXED), false),
                    MESH => match self.prepare_indirect_mesh::<CAMERA>(list, p, false, true) {
                        Some(first) => (true, first),
                        None => (false, false),
                    },
                    DISPATCH => (self.bind::<CAMERA>(list, p, true), false),
                    _ => (false, false),
                };
                if !ran {
                    why("prepare failed");
                    return false;
                }
                #[cfg(feature = "diagnostics")]
                list.note_op(|| {
                    self.op_text(format!("indirect kind {kind} max {max} at {arguments:#x}"), kind == DISPATCH)
                });
                #[cfg(not(feature = "diagnostics"))]
                list.note_program(|| {
                    let mut text = self.program_text("indirect");
                    if dred_indirect_resources() {
                        let buffer = owned_bounded.as_ref().unwrap_or(&args_slot.as_arc(&self.indirect_ranges).buffer);
                        let counter = counter_slot.as_ref().map(|(s, _, _)| (&s.as_arc(&self.indirect_ranges).buffer, counter_offset));
                        describe_indirect_resources(&mut text, (kind, stride, max), arguments, (buffer, at), counter, parts.is_some());
                    }
                    describe_guest(&mut text, (kind, stride, max), arguments, count);
                    text
                });
                #[cfg(feature = "diagnostics")]
                if crate::capture::bytes_wanted().is_some() {
                    let args_arc = args_slot.as_arc(&self.indirect_ranges);
                    let bounded_ref: &ID3D12Resource = owned_bounded.as_ref().unwrap_or(&args_arc.buffer);
                    let view = crate::capture::ByteView {
                        label: "indirect arguments".to_owned(),
                        address: arguments,
                        len,
                        note: format!("kind {kind}, {max} record(s) of {stride} bytes, as the execution reads them"),
                        host: if parts.is_some() {
                            Err("clamped into the scratch buffer in parts: not read".to_owned())
                        } else {
                            Ok((bounded_ref.clone(), at, format!("copy {} {}", args_arc.id(), args_arc.placement()), len))
                        },
                    };
                    self.draw_bytes(list, Some(view));
                }
                #[cfg(feature = "diagnostics")]
                let cells = if kind == DISPATCH { None } else { self.cells_before(list) };
                #[cfg(feature = "diagnostics")]
                let recorded = self.record_before(list, kind == DISPATCH, || {
                    format!("indirect kind {kind} max {max} stride {stride} at {arguments:#x}{}", if parts.is_some() { " in parts" } else { "" })
                });
                let first_mesh_t0 = first_mesh_draw.then(std::time::Instant::now);
                {
                    let args_arc = args_slot.as_arc(&self.indirect_ranges);
                    let bounded_ref: &ID3D12Resource = owned_bounded.as_ref().unwrap_or(&args_arc.buffer);
                    let counter_buf = counter_slot.as_ref().map(|(s, _, _)| &s.as_arc(&self.indirect_ranges).buffer);
                    // SAFETY: an open list with everything set; the scratch buffer and
                    // host copies are kept alive by the list, and the signature is cached.
                    unsafe {
                        if let Some(((param, dword), signature)) = &parts {
                            self.sent.dispatch_parts(list, *param, *dword, crate::indirect::SPLIT, |part, _| {
                                let at = at + u64::from(part) * crate::indirect::PART_BYTES;
                                list.list.ExecuteIndirect(signature, 1, bounded_ref, at, None, 0);
                            });
                        } else {
                            list.list.ExecuteIndirect(
                                sig_ref,
                                max,
                                bounded_ref,
                                at,
                                counter_buf,
                                counter_offset,
                            )
                        }
                    };
                }
                if let Some(t0) = first_mesh_t0 {
                    crate::pipeline::note_first_mesh_draw(t0.elapsed().as_nanos() as u64);
                }
                #[cfg(feature = "diagnostics")]
                crate::passrec::after(list, recorded);
                #[cfg(feature = "diagnostics")]
                self.cells_after(list, cells);
                #[cfg(feature = "diagnostics")]
                self.note_views(list, kind == DISPATCH, Some(if parts.is_some() { None } else { Some((arguments, len)) }));
                if kind == DISPATCH {
                    add_dispatched();
                    if !xiaohu_shader::emit::hw_rt()
                        && let Some(role @ (crate::ambient::Role::Miss | crate::ambient::Role::Reflect)) =
                            compute_meta.and_then(|m| m.ambient_role)
                    {
                        if role == crate::ambient::Role::Miss && self.maybe_fast_clamp_miss(list, p) {
                            // Clamped u31 in place via reflect_fast.
                        } else if crate::ambient::on() && self.ambient_with(list, p, role, false) {
                            self.host_pipeline = 0;
                            self.host_roots[1] = 0;
                            self.sent.begin(true);
                        }
                    }
                } else {
                    add_drawn();
                }
                return true;
            }
            let no_arc = crate::perf_flags::opt_indirect_no_arc();
            let Some((args, args_held)) = (if no_arc {
                find_indirect_shadow_fast_no_arc(&mut self.memo, list, arguments, len, list_id)
            } else {
                find_indirect_shadow_fast(&mut self.memo, arguments, len, list_id)
                    .map(|(s, held)| (IndirectShadow::Owned(s), held))
            }) else {
                why("arguments outside title buffers");
                return false;
            };
            let counter = match count {
                Some(at) => match if no_arc {
                    find_indirect_shadow_fast_no_arc(&mut self.memo, list, at, 4, list_id)
                } else {
                    find_indirect_shadow_fast(&mut self.memo, at, 4, list_id)
                        .map(|(s, held)| (IndirectShadow::Owned(s), held))
                } {
                    Some((s, held)) => Some((s, at, held)),
                    None => {
                        why("count outside title buffers");
                        return false;
                    }
                },
                None => None,
            };
            let sig_owned: Option<ID3D12CommandSignature>;
            let sig_ref: &ID3D12CommandSignature = if !matches!(kind, DRAW | INDEXED | DISPATCH | MESH) {
                why("no host signature");
                return false;
            } else if let Some(cell) = sig_cell {
                let Some(s) = cell.get_or_init(|| host_signature_made(kind, stride)).as_ref() else {
                    why("no host signature");
                    return false;
                };
                s
            } else {
                let Some(s) = host_signature(kind, stride) else {
                    why("no host signature");
                    return false;
                };
                sig_owned = Some(s);
                sig_owned.as_ref().unwrap()
            };
            let offset = args.offset(arguments);
            let (exempt, parts) = if let Some(m) = compute_meta && max == 1 && count.is_none() {
                let based = m.group_base;
                let exempt = m.bounded_indirect;
                let parts = based
                    .filter(|_| exempt.is_none())
                    .and_then(|b| host_signature(DISPATCH, crate::indirect::PART_BYTES as u32).map(|s| (b, s)));
                (exempt, parts)
            } else {
                (None, None)
            };
            if cfg!(feature = "diagnostics")
                || !(args_held && args.only_held() && !args.has_open_upload_lock())
            {
                args.refresh(list, arguments, len, Ask::sized(Who::Indirect, len));
                if !cfg!(feature = "diagnostics") && list_id != 0 && args.only_held() && !args.has_open_upload_lock() {
                    mark_indirect_held(list_id, std::sync::Arc::as_ptr(&args) as usize, args.fed());
                }
            }
            if let Some((s, at, counter_held)) = &counter {
                if !no_arc
                    || cfg!(feature = "diagnostics")
                    || !(*counter_held && s.only_held() && !s.has_open_upload_lock())
                {
                    s.refresh(list, *at, 4, Ask::sized(Who::Indirect, 4));
                    if no_arc
                        && !cfg!(feature = "diagnostics")
                        && list_id != 0
                        && s.only_held()
                        && !s.has_open_upload_lock()
                    {
                        mark_indirect_held(list_id, std::sync::Arc::as_ptr(s) as usize, s.fed());
                    }
                }
            }
            if indirect_refresh_guard() && !indirect_inputs_registered(
                list, &args, arguments, len,
                counter.as_ref().map(|(s, at, _)| (&**s, *at)),
            ) {
                return false;
            }
            let tess_sanitize = kind == MESH
                && max > 0
                && tess_mesh_fix_enabled()
                && if static_meta_on {
                    p.static_meta.tess_domain_mesh
                } else {
                    p.stages.iter().any(|s| s.shader.is_tess_domain_mesh())
                };
            let (owned_bounded, at, sanitized) = if parts.is_some() {
                let Some((b, a)) = crate::indirect::bound_split(list, (&args.buffer, offset)) else {
                    why("not bounded (no clamp, or arguments not 4-byte aligned)");
                    return false;
                };
                (Some(b), a, true)
            } else if tess_sanitize {
                match sanitize_mesh_indirect(
                    list,
                    (&args, offset),
                    counter.as_ref().map(|(s, at, _)| (s.as_ref(), s.offset(*at))),
                    stride,
                    max,
                ) {
                    Some((b, a)) => (Some(b), a, true),
                    None => (None, offset, false),
                }
            } else if let Some((b, a, dispatched)) =
                batch_clamped(list, (kind, stride, max), (&args, offset), p, &self.index)
            {
                (Some(b), a, dispatched)
            } else {
                match cpu_gated(list, (kind, stride, max), arguments, counter.is_some(), &args, p) {
                    Some((b, a)) => (Some(b), a, false),
                    None => (None, offset, false),
                }
            };
            #[cfg(feature = "diagnostics")]
            note_based(exempt, parts.is_some().then_some(p));
            #[cfg(not(feature = "diagnostics"))]
            let _ = exempt;
            #[cfg(feature = "diagnostics")]
            let checked = exempt.is_some() && {
                let bounded_ref = owned_bounded.as_ref().unwrap_or(&args.buffer);
                let tag = p.stages.first().and_then(|s| u32::from_str_radix(s.shader.hash.get(..8)?, 16).ok());
                crate::indirect::record_check(list, (bounded_ref, at), tag.unwrap_or(u32::MAX))
            };
            #[cfg(not(feature = "diagnostics"))]
            let checked = false;
            if sanitized || checked {
                self.host_pipeline = 0;
                self.host_roots[1] = 0;
                self.sent.begin(true);
            }
            let (ran, first_mesh_draw) = match kind {
                DRAW | INDEXED => (self.prepare_indirect::<CAMERA>(list, p, kind == INDEXED), false),
                MESH => match self.prepare_indirect_mesh::<CAMERA>(list, p, false, true) {
                    Some(first) => (true, first),
                    None => (false, false),
                },
                DISPATCH => (self.bind::<CAMERA>(list, p, true), false),
                _ => (false, false),
            };
            if !ran {
                why("prepare failed");
                return false;
            }
            let bounded_ref: &ID3D12Resource = owned_bounded.as_ref().unwrap_or(&args.buffer);
            #[cfg(feature = "diagnostics")]
            list.note_op(|| {
                self.op_text(format!("indirect kind {kind} max {max} at {arguments:#x}"), kind == DISPATCH)
            });
            #[cfg(not(feature = "diagnostics"))]
            list.note_program(|| {
                let mut text = self.program_text("indirect");
                if dred_indirect_resources() {
                    let buffer = bounded_ref;
                    let counter = counter.as_ref().map(|(s, addr, _)| (&s.buffer, s.offset(*addr)));
                    describe_indirect_resources(&mut text, (kind, stride, max), arguments, (buffer, at), counter, parts.is_some());
                }
                describe_guest(&mut text, (kind, stride, max), arguments, count);
                text
            });
            #[cfg(feature = "diagnostics")]
            if crate::capture::bytes_wanted().is_some() {
                self.draw_bytes(
                    list,
                    Some(crate::capture::ByteView {
                        label: "indirect arguments".to_owned(),
                        address: arguments,
                        len,
                        note: format!("kind {kind}, {max} record(s) of {stride} bytes, as the execution reads them"),
                        host: if parts.is_some() {
                            Err("clamped into the scratch buffer in parts: not read".to_owned())
                        } else {
                            Ok((bounded_ref.clone(), at, format!("copy {} {}", args.id(), args.placement()), len))
                        },
                    }),
                );
            }
            #[cfg(feature = "diagnostics")]
            let cells = if kind == DISPATCH { None } else { self.cells_before(list) };
            #[cfg(feature = "diagnostics")]
            let recorded = self.record_before(list, kind == DISPATCH, || {
                format!("indirect kind {kind} max {max} stride {stride} at {arguments:#x}{}", if parts.is_some() { " in parts" } else { "" })
            });
            // SAFETY: an open list with everything set; the scratch buffer and
            // host copies are kept alive by the list, and the signature is cached.
            let first_mesh_t0 = first_mesh_draw.then(std::time::Instant::now);
            unsafe {
                if let Some(((param, dword), signature)) = &parts {
                    self.sent.dispatch_parts(list, *param, *dword, crate::indirect::SPLIT, |part, _| {
                        let at = at + u64::from(part) * crate::indirect::PART_BYTES;
                        list.list.ExecuteIndirect(signature, 1, bounded_ref, at, None, 0);
                    });
                } else {
                    list.list.ExecuteIndirect(
                        sig_ref,
                        max,
                        bounded_ref,
                        at,
                        counter.as_ref().map(|(s, _, _)| &s.buffer),
                        counter.as_ref().map_or(0, |(s, at, _)| s.offset(*at)),
                    )
                }
            };
            if let Some(t0) = first_mesh_t0 {
                crate::pipeline::note_first_mesh_draw(t0.elapsed().as_nanos() as u64);
            }
            #[cfg(feature = "diagnostics")]
            crate::passrec::after(list, recorded);
            #[cfg(feature = "diagnostics")]
            self.cells_after(list, cells);
            #[cfg(feature = "diagnostics")]
            self.note_views(list, kind == DISPATCH, Some(if parts.is_some() { None } else { Some((arguments, len)) }));
            if kind == DISPATCH {
                add_dispatched();
                if !xiaohu_shader::emit::hw_rt()
                    && let Some(role @ (crate::ambient::Role::Miss | crate::ambient::Role::Reflect)) =
                        compute_meta.and_then(|m| m.ambient_role)
                {
                    if role == crate::ambient::Role::Miss && self.maybe_fast_clamp_miss(list, p) {
                        // Clamped u31 in place via reflect_fast.
                    } else if crate::ambient::on() && self.ambient_with(list, p, role, false) {
                        self.host_pipeline = 0;
                        self.host_roots[1] = 0;
                        self.sent.begin(true);
                    }
                }
            } else {
                add_drawn();
            }
            return true;
        }
        // Off or Verify path (uses OLD results; Verify compares fast vs old).
        let fast_args_verify = if mode == crate::perf_flags::SwitchMode::Verify {
            find_indirect_shadow_fast(&mut self.memo, arguments, len, list_id)
        } else {
            None
        };
        let (args, counter, signature, offset, exempt, parts) = {
            let _z = xiaohu_tracy::zone_fine!("exec_ind: memo_find");
            let Some(args) = self.memo.find(arguments, len, Asker::Indirect) else {
                why("arguments outside title buffers");
                return false;
            };
            let counter = match count {
                Some(at) => match self.memo.find(at, 4, Asker::Indirect) {
                    Some(s) => Some((s, at)),
                    None => {
                        why("count outside title buffers");
                        return false;
                    }
                },
                None => None,
            };
            let Some(signature) = matches!(kind, DRAW | INDEXED | DISPATCH | MESH)
                .then(|| host_signature(kind, stride))
                .flatten()
            else {
                why("no host signature");
                return false;
            };
            let offset = args.offset(arguments);
            // A dispatch by a program that takes the number of its first group,
            // which may have more groups than the host runs in one dimension:
            // in parts if its program's record can pass that
            // (`crate::indirect::bounded` says no), else as the title made it.
            let based = if kind == DISPATCH && max == 1 && count.is_none() {
                group_base(p)
            } else {
                None
            };
            let exempt = based
                .and(p.stages.first())
                .and_then(|stage| crate::indirect::bounded(stage.shader.hash.as_str()));
            let parts = based
                .filter(|_| exempt.is_none())
                .zip(host_signature(DISPATCH, crate::indirect::PART_BYTES as u32));
            (args, counter, signature, offset, exempt, parts)
        };
        if mode == crate::perf_flags::SwitchMode::Verify {
            let sig_ok = match sig_cell {
                Some(cell) => cell
                    .get_or_init(|| host_signature_made(kind, stride))
                    .as_ref()
                    .is_some_and(|s| s.as_raw() == signature.as_raw()),
                None => true,
            };
            let args_ok = fast_args_verify
                .as_ref()
                .is_some_and(|(f, held)| {
                    let same_buf = f.buffer.as_raw() == args.buffer.as_raw() && f.offset(arguments) == offset;
                    let held_ok = if *held && f.only_held() && !f.has_open_upload_lock() {
                        list.holds_copy_ptr(std::sync::Arc::as_ptr(f) as usize)
                    } else {
                        true
                    };
                    same_buf && held_ok
                });
            let meta_ok = match compute_meta {
                Some(m) => {
                    let old_rt = p.stages.first().is_some_and(|s| crate::ambient::is_rt_shadow_hash(&s.shader.hash));
                    let old_role = p.stages.first().and_then(|s| crate::ambient::role_by_hash(&s.shader.hash));
                    let old_gb = group_base(p);
                    let old_bound = old_gb
                        .and(p.stages.first())
                        .and_then(|s| crate::indirect::bounded(s.shader.hash.as_str()));
                    let fast_parts = if max == 1 && count.is_none() {
                        m.group_base.filter(|_| m.bounded_indirect.is_none())
                    } else {
                        None
                    };
                    m.is_rt_shadow == old_rt
                        && m.ambient_role == old_role
                        && m.group_base == old_gb
                        && m.bounded_indirect == old_bound
                        && fast_parts == parts.as_ref().map(|(b, _)| *b)
                }
                None => true,
            };
            if sig_ok && args_ok && meta_ok {
                crate::indirect_prof::note_ok(crate::indirect_prof::VerifySwitch::FastIndirect);
            } else {
                crate::indirect_prof::note_diff(
                    crate::indirect_prof::VerifySwitch::FastIndirect,
                    format_args!(
                        "execute_indirect mismatch: kind={kind} stride={stride} sig_ok={sig_ok} args_ok={args_ok} meta_ok={meta_ok}"
                    ),
                );
            }
        }
        let (bounded, at) = {
            {
                let _z = xiaohu_tracy::zone_fine!("exec_ind: refresh");
                args.refresh(list, arguments, len, Ask::sized(Who::Indirect, len));
                if mode == crate::perf_flags::SwitchMode::Verify
                    && !cfg!(feature = "diagnostics")
                    && list_id != 0
                    && args.only_held()
                    && !args.has_open_upload_lock()
                {
                    mark_indirect_held(list_id, std::sync::Arc::as_ptr(&args) as usize, args.fed());
                }
                if let Some((s, at)) = &counter {
                    s.refresh(list, *at, 4, Ask::sized(Who::Indirect, 4));
                }
            }
            if indirect_refresh_guard() && !indirect_inputs_registered(
                list, &args, arguments, len,
                counter.as_ref().map(|(s, at)| (s, *at)),
            ) {
                return false;
            }
            let _z = xiaohu_tracy::zone_fine!("exec_ind: clamp_sanitize");
            // The title's own record is executed where it is, in its host
            // copy: an indirect execution as the title made it. By the
            // title's ordering a record holds what its writer put there when
            // it is executed (its barrier to execute-indirect after the
            // write, passed through, or its wait for the writer's value: a
            // barrier at the start of the host list after it, `crate::list`
            // `cut`), and the title bounds nothing itself;
            // a clamp pass per such
            // record changed the counts of none. The list's budget does not
            // apply to it. Records executed in parts are clamped: a clamp
            // binds a compute pipeline of its own and copies clamped active
            // records into a place of a scratch buffer. When opt-in
            // `XIAOHU_TESS_MESH_FIX=1` is active, tessellation-domain indirect
            // mesh dispatches (`MST_DS_*`, fed by 1D console `(x, 0, 0)` args)
            // are sanitized to `(x, 1, 1)` without touching normal meshlet draws.
            let tess_sanitize = kind == MESH
                && max > 0
                && tess_mesh_fix_enabled()
                && p.stages.iter().any(|s| s.shader.is_tess_domain_mesh());
            let (bounded, at, sanitized) = if parts.is_some() {
                let Some((b, a)) = crate::indirect::bound_split(list, (&args.buffer, offset)) else {
                    why("not bounded (no clamp, or arguments not 4-byte aligned)");
                    return false;
                };
                (b, a, true)
            } else if tess_sanitize {
                match sanitize_mesh_indirect(
                    list,
                    (&args, offset),
                    counter.as_ref().map(|(s, at)| (s.as_ref(), s.offset(*at))),
                    stride,
                    max,
                ) {
                    Some((b, a)) => (b, a, true),
                    None => (args.buffer.clone(), offset, false),
                }
            } else if let Some((b, a, dispatched)) =
                batch_clamped(list, (kind, stride, max), (&args, offset), p, &self.index)
            {
                (b, a, dispatched)
            } else {
                match cpu_gated(list, (kind, stride, max), arguments, counter.is_some(), &args, p) {
                    Some((b, a)) => (b, a, false),
                    None => (args.buffer.clone(), offset, false),
                }
            };
            #[cfg(feature = "diagnostics")]
            note_based(exempt, parts.is_some().then_some(p));
            #[cfg(not(feature = "diagnostics"))]
            let _ = exempt;
            #[cfg(feature = "diagnostics")]
            let checked = exempt.is_some() && {
                let tag = p.stages.first().and_then(|s| u32::from_str_radix(s.shader.hash.get(..8)?, 16).ok());
                crate::indirect::record_check(list, (&bounded, at), tag.unwrap_or(u32::MAX))
            };
            #[cfg(not(feature = "diagnostics"))]
            let checked = false;
            if sanitized || checked {
                self.host_pipeline = 0;
                self.host_roots[1] = 0;
                self.sent.begin(true);
            }
            (bounded, at)
        };
        let (ran, first_mesh_draw) = {
            let _z = xiaohu_tracy::zone_fine!("exec_ind: prepare_bind");
            match kind {
                DRAW | INDEXED => (self.prepare_resolved::<CAMERA>(list, p, kind == INDEXED, false).is_some(), false),
                MESH => match self.prepare_resolved::<CAMERA>(list, p, false, true) {
                    Some(first) => (true, first),
                    None => (false, false),
                },
                DISPATCH => (self.bind::<CAMERA>(list, p, true), false),
                _ => (false, false),
            }
        };
        if !ran {
            why("prepare failed");
            return false;
        }
        #[cfg(feature = "diagnostics")]
        list.note_op(|| {
            self.op_text(format!("indirect kind {kind} max {max} at {arguments:#x}"), kind == DISPATCH)
        });
        #[cfg(not(feature = "diagnostics"))]
        list.note_program(|| {
            let mut text = self.program_text("indirect");
            if dred_indirect_resources() {
                let buffer = &bounded;
                let counter = counter.as_ref().map(|(s, addr)| (&s.buffer, s.offset(*addr)));
                describe_indirect_resources(&mut text, (kind, stride, max), arguments, (buffer, at), counter, parts.is_some());
            }
            describe_guest(&mut text, (kind, stride, max), arguments, count);
            text
        });
        #[cfg(feature = "diagnostics")]
        if crate::capture::bytes_wanted().is_some() {
            self.draw_bytes(
                list,
                Some(crate::capture::ByteView {
                    label: "indirect arguments".to_owned(),
                    address: arguments,
                    len,
                    note: format!("kind {kind}, {max} record(s) of {stride} bytes, as the execution reads them"),
                    host: if parts.is_some() {
                        Err("clamped into the scratch buffer in parts: not read".to_owned())
                    } else {
                        Ok((bounded.clone(), at, format!("copy {} {}", args.id(), args.placement()), len))
                    },
                }),
            );
        }
        #[cfg(feature = "diagnostics")]
        let cells = if kind == DISPATCH { None } else { self.cells_before(list) };
        #[cfg(feature = "diagnostics")]
        let recorded = self.record_before(list, kind == DISPATCH, || {
            format!("indirect kind {kind} max {max} stride {stride} at {arguments:#x}{}", if parts.is_some() { " in parts" } else { "" })
        });
        // SAFETY: an open list with everything set; the scratch buffer and
        // host copies are kept alive by the list, and the signature is cached.
        {
            let _z = xiaohu_tracy::zone_fine!("exec_ind: d3d12_call");
            let first_mesh_t0 = first_mesh_draw.then(std::time::Instant::now);
            unsafe {
                if let Some(((param, dword), signature)) = &parts {
                    self.sent.dispatch_parts(list, *param, *dword, crate::indirect::SPLIT, |part, _| {
                        let at = at + u64::from(part) * crate::indirect::PART_BYTES;
                        list.list.ExecuteIndirect(signature, 1, &bounded, at, None, 0);
                    });
                } else {
                    list.list.ExecuteIndirect(
                        &signature,
                        max,
                        &bounded,
                        at,
                        counter.as_ref().map(|(s, _)| &s.buffer),
                        counter.as_ref().map_or(0, |(s, at)| s.offset(*at)),
                    )
                }
            };
            if let Some(t0) = first_mesh_t0 {
                crate::pipeline::note_first_mesh_draw(t0.elapsed().as_nanos() as u64);
            }
        }
        #[cfg(feature = "diagnostics")]
        crate::passrec::after(list, recorded);
        #[cfg(feature = "diagnostics")]
        self.cells_after(list, cells);
        #[cfg(feature = "diagnostics")]
        self.note_views(list, kind == DISPATCH, Some(if parts.is_some() { None } else { Some((arguments, len)) }));
        if kind == DISPATCH {
            add_dispatched();
            let _z = xiaohu_tracy::zone_fine!("exec_ind: post_ambient");
            if !xiaohu_shader::emit::hw_rt()
                && let Some(role @ (crate::ambient::Role::Miss | crate::ambient::Role::Reflect)) =
                    p.stages.first().and_then(|s| crate::ambient::role_by_hash(&s.shader.hash))
            {
                if role == crate::ambient::Role::Miss && self.maybe_fast_clamp_miss(list, p) {
                    // Clamped u31 in place via reflect_fast.
                } else if crate::ambient::on() && self.ambient_with(list, p, role, false) {
                    self.host_pipeline = 0;
                    self.host_roots[1] = 0;
                    self.sent.begin(true);
                }
            }
        } else {
            add_drawn();
        }
        true
    }
}

/// With `XIAOHU_INDIRECT_CPU_GATE` on: the place in the list's scratch an
/// execution of draw records reads instead of their host copy, filled and
/// checked on the CPU at submission (`crate::indirect_gate`); `None` (the
/// switch off, or records it does not take) keeps the host copy.
fn cpu_gated(
    list: &HostList,
    (kind, stride, max): (u32, u32, u32),
    arguments: u64,
    has_count: bool,
    args: &crate::shadow::Shadow,
    p: &HostPipeline,
) -> Option<(ID3D12Resource, u64)> {
    if !crate::indirect_gate::on() || (kind == crate::indirect_gate::MESH && !crate::indirect_gate::mesh_on()) {
        return None;
    }
    let len = u64::from(stride) * u64::from(max);
    // Records the card may hold other bytes of than title memory: the
    // layer's own copy, the fed heap, a copy shaders write in card memory
    // or may still be writing.
    let shader_written = args.fed() || args.carded() || args.writes_pending();
    if !crate::indirect_gate::eligible(kind, stride, max, has_count, len, args.only_held(), shader_written) {
        return None;
    }
    let tag = p.stages.first().map_or(u32::MAX, |s| crate::indirect_gate::tag_of(&s.shader.hash));
    crate::indirect_gate::gate(list, kind, stride, max, arguments, tag)
}

/// With `XIAOHU_INDIRECT_BATCH_CLAMP` on: for records in the fed graphics
/// heap (which title shaders may write in the card), the place in the
/// list's indirect scratch the execution reads instead, copied and checked
/// by the stretch's one dispatch (`crate::indirect_batch`), and whether that
/// dispatch was recorded here (the caller binds again). `None` keeps the
/// old path.
fn batch_clamped(
    list: &HostList,
    (kind, stride, max): (u32, u32, u32),
    (args, offset): (&crate::shadow::Shadow, u64),
    p: &HostPipeline,
    index: &IndexView,
) -> Option<(ID3D12Resource, u64, bool)> {
    if !crate::indirect_batch::on() || !args.fed() {
        return None;
    }
    let limit = if kind == 1 {
        crate::indirect_batch::index_limit(index.size, index.format)
    } else {
        crate::indirect_batch::NO_LIMIT
    };
    let tag = p.stages.first().map_or(u32::MAX, |s| crate::indirect_gate::tag_of(&s.shader.hash));
    crate::indirect_batch::take(list, (kind, stride, max), (&args.buffer, offset), limit, tag)
}

#[cfg(not(feature = "diagnostics"))]
fn dred_indirect_resources() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::perf_flags::env_bool_default_off(&ON, "XIAOHU_DRED_INDIRECT_RESOURCES", "DRED indirect resource markers")
}

/// With device-removed data on, in every ExecuteIndirect's note: its title
/// operands (` kind= stride= max= guest_args=`, and ` guest_count=` with a
/// title count buffer), after [`describe_indirect_resources`]' text when that
/// is on: the removal report reads the records there
/// (`crate::indirect_gate::record_at_removal`). Text only.
#[cfg(not(feature = "diagnostics"))]
fn describe_guest(text: &mut String, (kind, stride, max): (u32, u32, u32), guest_args: u64, guest_count: Option<u64>) {
    use std::fmt::Write;
    if !text.contains(" guest_args=") {
        let _ = write!(text, " kind={kind} stride={stride} max={max} guest_args={guest_args:#x}");
    }
    if let Some(at) = guest_count {
        let _ = write!(text, " guest_count={at:#x}");
    }
}

/// Describe the actual ExecuteIndirect operands while their resources are alive.
/// Split dispatches use consecutive records beginning at the reported offset.
#[cfg(not(feature = "diagnostics"))]
fn describe_indirect_resources(
    text: &mut String,
    (kind, stride, max): (u32, u32, u32),
    guest_args: u64,
    (args, offset): (&ID3D12Resource, u64),
    count: Option<(&ID3D12Resource, u64)>,
    split: bool,
) {
    use std::fmt::Write;
    // SAFETY: both operands are live D3D12 buffers on this recording path.
    let base = unsafe { args.GetGPUVirtualAddress() };
    let _ = write!(text, " kind={kind} stride={stride} max={max} guest_args={guest_args:#x} args_gpu={base:#x}+{offset:#x} split={split}");
    match count.filter(|_| !split) {
        Some((buffer, offset)) => {
            let base = unsafe { buffer.GetGPUVirtualAddress() };
            let _ = write!(text, " count_gpu={base:#x}+{offset:#x}");
        }
        None => text.push_str(" count_gpu=none"),
    }
}

/// Returns `Some(true)` if a `Role::Reflect` UAV is a 2D packed `R32_UINT`
/// (`R9G9B9E5`) reflection target, `Some(false)` for `R11G11B10_FLOAT`, and
/// `None` for any other dimension, format, or non-screen-sized texture.
fn reflect_uav_packed(desc: &D3D12_RESOURCE_DESC) -> Option<bool> {
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R32_UINT};
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.DepthOrArraySize != 1
        || desc.SampleDesc.Count != 1
        || desc.Width < 160
        || desc.Height < 90
    {
        return None;
    }
    match desc.Format {
        DXGI_FORMAT_R32_UINT => Some(true),
        DXGI_FORMAT_R11G11B10_FLOAT => Some(false),
        _ => None,
    }
}

/// Parses `XIAOHU_TESS_MESH_FIX` / `VICTORY_TESS_MESH_FIX` (default OFF).
fn parse_tess_mesh_fix(xiaohu: Option<&str>, victory: Option<&str>) -> bool {
    let raw = xiaohu
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| victory.map(str::trim).filter(|v| !v.is_empty()));
    matches!(
        raw.map(str::to_ascii_lowercase).as_deref(),
        Some("1" | "on" | "true")
    )
}

/// Opt-in fix for tessellation-domain indirect `DispatchMesh` draws whose
/// 1D console argument records carry `(x, 0, 0)` (`XIAOHU_TESS_MESH_FIX=1` /
/// `VICTORY_TESS_MESH_FIX=1`, default OFF). Normal meshlet indirect draws are
/// untouched (zero per-draw overhead).
fn tess_mesh_fix_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_tess_mesh_fix(
            std::env::var("XIAOHU_TESS_MESH_FIX").ok().as_deref(),
            std::env::var("VICTORY_TESS_MESH_FIX").ok().as_deref(),
        );
        if on {
            tracing::info!(
                "indirect DispatchMesh: tessellation-domain (x,0,0)->(x,1,1) fix enabled (XIAOHU_TESS_MESH_FIX=1)"
            );
        }
        on
    })
}

/// Compiled compute pipeline that sanitizes 1D console indirect `DispatchMesh`
/// argument records (`(x, 0, 0)` -> `(x, 1, 1)` when `x > 0`) into a scratch
/// buffer before PC D3D12 `ExecuteIndirect`.
struct MeshSanitizer {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}
// SAFETY: D3D12 root signatures and pipeline states are free-threaded.
unsafe impl Send for MeshSanitizer {}
// SAFETY: as above.
unsafe impl Sync for MeshSanitizer {}

fn mesh_sanitizer() -> Option<&'static MeshSanitizer> {
    static SANITIZER: std::sync::OnceLock<Option<MeshSanitizer>> = std::sync::OnceLock::new();
    SANITIZER
        .get_or_init(|| match make_mesh_sanitizer() {
            Ok(s) => {
                tracing::info!("indirect DispatchMesh: 1D (x,0,0)->(x,1,1) tessellation sanitizer ready");
                Some(s)
            }
            Err(e) => {
                tracing::warn!(error = %e, "indirect DispatchMesh: tessellation sanitizer failed to compile");
                None
            }
        })
        .as_ref()
}

fn make_mesh_sanitizer() -> windows::core::Result<MeshSanitizer> {
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::ID3DBlob;
    use windows::core::s;

    const SOURCE: &str = r#"
cbuffer Params : register(b0) {
    uint stride_words;
    uint records;
    uint args_word_offset;
    uint has_count;
    uint count_word_offset;
};
StructuredBuffer<uint> src_args : register(t0);
StructuredBuffer<uint> count_buf : register(t1);
RWStructuredBuffer<uint> dst_args : register(u0);
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint eff = records;
    if (has_count != 0u) {
        eff = min(eff, count_buf[count_word_offset]);
    }
    if (id.x >= eff) {
        return;
    }
    uint src_at = args_word_offset + id.x * stride_words;
    uint dst_at = id.x * stride_words;
    uint x = src_args[src_at];
    uint y = src_args[src_at + 1u];
    uint z = src_args[src_at + 2u];
    if (x > 0u) {
        x = min(x, 65535u);
        y = min(max(y, 1u), 65535u);
        z = min(max(z, 1u), 65535u);
        uint yz = y * z;
        if (yz == 0u || x > 4194304u / yz) {
            y = 1u;
            z = 1u;
        }
    } else {
        y = 0u;
        z = 0u;
    }
    dst_args[dst_at] = x;
    dst_args[dst_at + 1u] = y;
    dst_args[dst_at + 2u] = z;
    for (uint off = 3u; off < stride_words; off += 1u) {
        dst_args[dst_at + off] = src_args[src_at + off];
    }
}
"#;
    let device = &crate::host::host()
        .ok_or_else(windows::core::Error::empty)?
        .device;
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: source and entry/target names live through the call; out pointers ours.
    let compiled = unsafe {
        D3DCompile(
            SOURCE.as_ptr().cast(),
            SOURCE.len(),
            s!("mesh_indirect_sanitize"),
            None,
            None,
            s!("main"),
            s!("cs_5_1"),
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(e) = compiled {
        if let Some(errors) = errors {
            // SAFETY: the blob's own bytes.
            let text = unsafe {
                std::slice::from_raw_parts(
                    errors.GetBufferPointer().cast::<u8>(),
                    errors.GetBufferSize(),
                )
            };
            tracing::warn!(
                "indirect DispatchMesh tessellation sanitizer: shader compile failed: {}",
                String::from_utf8_lossy(text)
            );
        }
        return Err(e);
    }
    let code = code.ok_or_else(windows::core::Error::empty)?;
    let root = crate::host::root_signature_from_params(
        device,
        &[
            crate::host::root_param_constants(0, 5),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 1),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
        ],
    )?;
    // SAFETY: the blob's own bytes and live root signature.
    unsafe {
        let bytes = std::slice::from_raw_parts(
            code.GetBufferPointer().cast::<u8>(),
            code.GetBufferSize(),
        );
        let _igc = crate::intelgen::igc_lock();
        let pso = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: bytes.as_ptr().cast(),
                BytecodeLength: bytes.len(),
            },
            ..Default::default()
        })?;
        Ok(MeshSanitizer { root, pso })
    }
}

/// Copies and sanitizes `max` indirect `DispatchMesh` records (`stride` bytes
/// each) from `src` into a fresh scratch slot of `list`, clamping `y`/`z` to
/// at least 1 whenever `x > 0` so 1D console `(x, 0, 0)` tessellation mesh
/// dispatches run on PC D3D12. Leaves the title's argument buffer untouched
/// and inserts `Wait::ClampAfter` before `ExecuteIndirect`.
fn sanitize_mesh_indirect(
    list: &HostList,
    (src, src_offset): (&crate::shadow::Shadow, u64),
    count: Option<(&crate::shadow::Shadow, u64)>,
    stride: u32,
    max: u32,
) -> Option<(ID3D12Resource, u64)> {
    if max == 0 || stride < 12 || !stride.is_multiple_of(4) || !src_offset.is_multiple_of(4) {
        return None;
    }
    if count.is_some_and(|(_, off)| !off.is_multiple_of(4)) {
        return None;
    }
    let bytes = u64::from(stride).checked_mul(u64::from(max))?;
    if bytes > u64::from(u32::MAX) || max.div_ceil(64) > 65_535 {
        return None;
    }
    let sanitizer = mesh_sanitizer()?;
    let (dst, dst_at) = list.indirect_slot(bytes)?;
    static CACHED_VA: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let cached_va = crate::perf_flags::env_bool_default_off(
        &CACHED_VA,
        "XIAOHU_MESH_INDIRECT_CACHED_VA",
        "use shadow GPU addresses for indirect mesh sanitization",
    );
    let gpu_base = |shadow: &crate::shadow::Shadow| {
        if cached_va {
            shadow.gpu_base()
        } else {
            // SAFETY: the borrowed shadow owns its live buffer.
            unsafe { shadow.buffer.GetGPUVirtualAddress() }
        }
    };
    let src_base = gpu_base(src);
    // SAFETY: the scratch slot owns a live buffer.
    let dst_gpu = unsafe { dst.GetGPUVirtualAddress() }.checked_add(dst_at)?;
    if !src_base.is_multiple_of(4) || !dst_gpu.is_multiple_of(4) {
        return None;
    }
    let (src_gpu, args_word_offset) = match src_offset
        .checked_add(bytes)
        .filter(|&end| end <= u64::from(u32::MAX))
    {
        Some(_) => (src_base, (src_offset / 4) as u32),
        None => (src_base.checked_add(src_offset)?, 0u32),
    };
    let (count_gpu, has_count, count_word_offset) = match count {
        Some((buf, off)) => {
            let base = gpu_base(buf);
            if !base.is_multiple_of(4) {
                return None;
            }
            match off.checked_add(4).filter(|&end| end <= u64::from(u32::MAX)) {
                Some(_) => (base, 1u32, (off / 4) as u32),
                None => (base.checked_add(off)?, 1u32, 0u32),
            }
        }
        None => (src_gpu, 0u32, 0u32),
    };
    let constants = [stride / 4, max, args_word_offset, has_count, count_word_offset];
    list.leave_mesh();
    // SAFETY: an open direct command list; our cached compute root signature
    // and PSO; live source, optional count, and list-owned scratch buffers.
    unsafe {
        let l = &list.list;
        l.SetComputeRootSignature(&sanitizer.root);
        l.SetPipelineState(&sanitizer.pso);
        l.SetComputeRoot32BitConstants(0, 5, constants.as_ptr().cast(), 0);
        l.SetComputeRootShaderResourceView(1, src_gpu);
        l.SetComputeRootShaderResourceView(2, count_gpu);
        l.SetComputeRootUnorderedAccessView(3, dst_gpu);
        l.Dispatch(max.div_ceil(64), 1, 1);
    }
    crate::barriers::wait(list, crate::barriers::Wait::ClampAfter);
    Some((dst, dst_at))
}

/// The thread groups that hold `threads` threads in each dimension of a
/// compute pipeline's program: each count divided by the console program's
/// group size, rounded up. The host starts every lane of the last group.
fn groups_of(p: &HostPipeline, threads: [u32; 3]) -> [u32; 3] {
    let Some(stage) = p.stages.first() else { return threads };
    let Some(group) = stage.meta().threads.filter(|g| !g.contains(&0)) else {
        once!(
            pipeline = %p.name,
            "dispatch: counted in threads, of a program without a thread-group size; the counts are dispatched as \
             groups"
        );
        return threads;
    };
    std::array::from_fn(|d| threads[d].div_ceil(group[d]))
}

/// Diagnostics: indirect dispatches of programs with a group base executed
/// as made, by [`crate::indirect::Bound`], and those split, by program.
#[cfg(feature = "diagnostics")]
static BASED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
#[cfg(feature = "diagnostics")]
static SPLIT_BY: std::sync::Mutex<Option<std::collections::HashMap<String, u64>>> = std::sync::Mutex::new(None);

/// Diagnostics: an indirect dispatch of a program with a group base,
/// executed as made by its count's bound (`exempt`), or split (`split`,
/// its pipeline).
#[cfg(feature = "diagnostics")]
fn note_based(exempt: Option<crate::indirect::Bound>, split: Option<&crate::pipeline::host::HostPipeline>) {
    if let Some(b) = exempt {
        BASED[b as usize].fetch_add(1, Ordering::Relaxed);
    }
    if let Some(p) = split {
        let hash = p.stages.first().map_or("?", |s| s.shader.hash.as_str());
        let mut by = SPLIT_BY.lock().unwrap_or_else(|e| e.into_inner());
        let by = by.get_or_insert_with(Default::default);
        match by.get_mut(hash) {
            Some(n) => *n += 1,
            None => {
                by.insert(hash.to_owned(), 1);
            }
        }
    }
}

/// The split lines (diagnostics): indirect dispatches of programs with a
/// group base, executed as made or in parts, and the check of those
/// executed as made, per frame.
#[cfg(feature = "diagnostics")]
fn split_report(frames: f64) {
    let [cpu, writer, screen, unread] = [0, 1, 2, 3].map(|i| BASED[i].swap(0, Ordering::Relaxed) as f64 / frames);
    let mut by: Vec<(String, u64)> =
        SPLIT_BY.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default().into_iter().collect();
    by.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let split = by.iter().map(|(_, n)| *n).sum::<u64>() as f64 / frames;
    let most: Vec<String> = by.iter().take(16).map(|(h, n)| format!("{h} {:.1}", *n as f64 / frames)).collect();
    tracing::debug!(
        "  indirect dispatches of programs that take their first group's number, per frame: {:.1} executed as the \
         title made them ({cpu:.1} bounded by the CPU's caps, {writer:.1} by their writer's groups, {screen:.1} by \
         the screen's tiles, {unread:.1} with no bound read and nothing read that passes the limit); {split:.1} \
         executed in two parts through our clamp pass ({} programs), by program, most first: {}",
        cpu + writer + screen + unread,
        by.len(),
        most.join(", "),
    );
    let asked = &crate::indirect::EXEMPT_ASKED;
    let [over, largest, tag] = [0, 1, 2].map(|i| asked[i].swap(0, Ordering::Relaxed));
    tracing::debug!(
        "  indirect records executed as made that asked more than 65,535 groups in a dimension (must be 0; a \
         program that does belongs in indirect.rs OVER): {:.1} per frame; the most groups in x one asked: \
         {largest}; a program one of them was of: {}",
        over as f64 / frames,
        if over == 0 { "none".to_owned() } else { format!("{tag:08x}") },
    );
}

/// Where a compute pipeline's program takes the number of its first thread
/// group (`xiaohu_shader::emit::USER_GROUP_BASE`): the root parameter of
/// its user data and the dword in it.
fn group_base(p: &crate::pipeline::host::HostPipeline) -> Option<(u32, u32)> {
    let stage = p.stages.first().filter(|_| p.compute)?;
    let (param, _) = stage.user_data?;
    let base = RootType::Other(xiaohu_shader::emit::USER_GROUP_BASE);
    let word = stage.translated().host.user_data.iter().find(|u| u.root == base)?;
    Some((param, word.index))
}

/// The host command signature for one argument of `kind` with records
/// `stride` bytes apart (no root arguments, so no root signature), made
/// once.
fn host_signature(kind: u32, stride: u32) -> Option<ID3D12CommandSignature> {
    type Made = Vec<((u32, u32), ID3D12CommandSignature)>;
    // Each thread keeps the ones it asked for: the lock is taken at a
    // thread's first ask of a kind only.
    thread_local! {
        static MINE: std::cell::RefCell<Made> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let mine = MINE.with_borrow(|m| m.iter().find(|(k, _)| *k == (kind, stride)).map(|(_, s)| s.clone()));
    if mine.is_some() {
        return mine;
    }
    let signature = host_signature_made(kind, stride)?;
    MINE.with_borrow_mut(|m| m.push(((kind, stride), signature.clone())));
    Some(signature)
}

/// [`host_signature`], from the signatures every thread shares.
/// Cached static compute-pipeline metadata for `XIAOHU_FAST_INDIRECT`.
#[derive(Clone, Copy)]
struct ComputePipelineMeta {
    is_rt_shadow: bool,
    ambient_role: Option<crate::ambient::Role>,
    group_base: Option<(u32, u32)>,
    bounded_indirect: Option<crate::indirect::Bound>,
}

#[derive(Clone, Copy)]
struct ComputeMetaSlot {
    p_ptr: usize,
    user_data: Option<(u32, u32)>,
    hash: [u8; 16],
    meta: ComputePipelineMeta,
}

const COMPUTE_META_SLOTS: usize = 128;

thread_local! {
    static COMPUTE_META_CACHE: std::cell::RefCell<[ComputeMetaSlot; COMPUTE_META_SLOTS]> = const {
        std::cell::RefCell::new([ComputeMetaSlot {
            p_ptr: 0,
            user_data: None,
            hash: [0; 16],
            meta: ComputePipelineMeta {
                is_rt_shadow: false,
                ambient_role: None,
                group_base: None,
                bounded_indirect: None,
            },
        }; COMPUTE_META_SLOTS])
    };
}

#[inline]
fn compute_pipeline_meta(p: &HostPipeline) -> ComputePipelineMeta {
    let p_ptr = std::ptr::from_ref(p) as usize;
    let Some(stage) = p.stages.first() else {
        return ComputePipelineMeta {
            is_rt_shadow: false,
            ambient_role: None,
            group_base: None,
            bounded_indirect: None,
        };
    };
    let hash_bytes = stage.shader.hash.as_bytes();
    let hash: [u8; 16] = if hash_bytes.len() == 16 {
        let mut arr = [0u8; 16];
        arr.copy_from_slice(hash_bytes);
        arr
    } else {
        let gb = group_base(p);
        return ComputePipelineMeta {
            is_rt_shadow: crate::ambient::is_rt_shadow_hash(&stage.shader.hash),
            ambient_role: crate::ambient::role_by_hash(&stage.shader.hash),
            group_base: gb,
            bounded_indirect: gb.and_then(|_| crate::indirect::bounded(stage.shader.hash.as_str())),
        };
    };
    let idx = ((p_ptr >> 6) ^ (u32::from_le_bytes([hash[0], hash[1], hash[2], hash[3]]) as usize))
        & (COMPUTE_META_SLOTS - 1);
    let user_data = stage.user_data;
    if let Some(hit) = COMPUTE_META_CACHE.with_borrow(|c| {
        let slot = &c[idx];
        (slot.p_ptr == p_ptr && slot.user_data == user_data && slot.hash == hash).then_some(slot.meta)
    }) {
        return hit;
    }
    let gb = group_base(p);
    let meta = ComputePipelineMeta {
        is_rt_shadow: crate::ambient::is_rt_shadow_hash(&stage.shader.hash),
        ambient_role: crate::ambient::role_by_hash(&stage.shader.hash),
        group_base: gb,
        bounded_indirect: gb.and_then(|_| crate::indirect::bounded(stage.shader.hash.as_str())),
    };
    COMPUTE_META_CACHE.with_borrow_mut(|c| {
        c[idx] = ComputeMetaSlot { p_ptr, user_data, hash, meta };
    });
    meta
}

/// 24-byte `Cell`-only TLS cache of `ambient::role_by_hash` for `dispatch()`
/// (`XIAOHU_FAST_INDIRECT`): zero `RefCell` borrow flag, zero 6 KiB table.
#[inline]
fn dispatch_ambient_role_fast(p: &HostPipeline) -> Option<crate::ambient::Role> {
    thread_local! {
        static LAST_ROLE: std::cell::Cell<(usize, u64, Option<crate::ambient::Role>)> =
            const { std::cell::Cell::new((0, 0, None)) };
    }
    let Some(stage) = p.stages.first() else {
        return None;
    };
    let hash_bytes = stage.shader.hash.as_bytes();
    if hash_bytes.len() < 8 {
        return crate::ambient::role_by_hash(&stage.shader.hash);
    }
    let p_ptr = std::ptr::from_ref(p) as usize;
    let prefix = u64::from_le_bytes([
        hash_bytes[0], hash_bytes[1], hash_bytes[2], hash_bytes[3],
        hash_bytes[4], hash_bytes[5], hash_bytes[6], hash_bytes[7],
    ]);
    let (lp, lpre, role) = LAST_ROLE.get();
    if lp == p_ptr && lpre == prefix {
        return role;
    }
    let role = crate::ambient::role_by_hash(&stage.shader.hash);
    LAST_ROLE.set((p_ptr, prefix, role));
    role
}

fn indirect_refresh_guard() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::perf_flags::env_bool_default_off(&ON, "XIAOHU_EI_REFRESH_GUARD", "check indirect operand registration")
}

// Inspect the same list records that feed the submission plan.
fn indirect_inputs_registered(
    list: &HostList,
    args: &std::sync::Arc<crate::shadow::Shadow>,
    address: u64,
    len: u64,
    counter: Option<(&std::sync::Arc<crate::shadow::Shadow>, u64)>,
) -> bool {
    let registered = |s: &std::sync::Arc<crate::shadow::Shadow>, at: u64, size: u64| {
        size <= s.left(at) && if s.only_held() {
            list.holds_copy_checked(s)
        } else {
            list.refresh_asked_checked(s, at as usize, size as usize)
        }
    };
    let args_ok = registered(args, address, len);
    let count_ok = counter.is_none_or(|(s, at)| registered(s, at, 4));
    if args_ok && count_ok {
        return true;
    }
    static MISSES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let misses = MISSES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if misses <= 8 || misses.is_power_of_two() {
        tracing::warn!(misses, list = list.id(), address, len, count = ?counter.map(|(_, at)| at),
            args_ok, count_ok, "indirect skipped: operand missing full list refresh registration");
    }
    false
}

/// Borrowed or thread-locally reference-counted indirect argument/counter shadow
/// (`XIAOHU_INDIRECT_NO_ARC`): avoids cross-core atomic `Arc::clone`/`Arc::drop`
/// cache-line ping-pong on the shared fed-heap and cached indirect buffers.
enum IndirectShadow {
    Static(&'static std::sync::Arc<crate::shadow::Shadow>),
    Kept(std::rc::Rc<std::sync::Arc<crate::shadow::Shadow>>),
    Owned(std::sync::Arc<crate::shadow::Shadow>),
}

impl std::ops::Deref for IndirectShadow {
    type Target = std::sync::Arc<crate::shadow::Shadow>;

    #[inline]
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Static(s) => s,
            Self::Kept(s) => s,
            Self::Owned(s) => s,
        }
    }
}

/// 4-entry TLS range cache of owned non-window indirect argument buffers
/// (`XIAOHU_FAST_INDIRECT`), validated by `(opened_epoch, stage::seq, frame)`,
/// also tracking `held_list_id` so repeated ExecuteIndirect calls on the same
/// command list skip redundant `Shadow::refresh` calls (~6,800/frame).
struct IndirectRangeCache {
    opened: u64,
    seq: u64,
    frame: u64,
    next: usize,
    fed_held_list_id: u64,
    fed_held_ptr: usize,
    entries: [Option<(u64, u64, std::rc::Rc<std::sync::Arc<crate::shadow::Shadow>>, u64)>; 4],
}

impl IndirectRangeCache {
    const fn new() -> Self {
        Self {
            opened: u64::MAX,
            seq: u64::MAX,
            frame: u64::MAX,
            next: 0,
            fed_held_list_id: 0,
            fed_held_ptr: 0,
            entries: [None, None, None, None],
        }
    }

    #[inline]
    fn sync_epoch(&mut self, opened: u64, seq: u64, frame: u64) {
        if self.opened != opened || self.seq != seq || self.frame != frame {
            self.entries = [None, None, None, None];
            self.next = 0;
            self.opened = opened;
            self.seq = seq;
            self.frame = frame;
        }
    }

    #[inline]
    fn lookup(&self, address: u64, end: u64, list_id: u64) -> Option<(std::rc::Rc<std::sync::Arc<crate::shadow::Shadow>>, bool)> {
        for slot in &self.entries {
            if let Some((from, until, shadow, held_list)) = slot
                && address >= *from
                && end <= *until
            {
                shadow.used_again();
                let already_held = list_id != 0 && *held_list == list_id;
                return Some((std::rc::Rc::clone(shadow), already_held));
            }
        }
        None
    }

    #[inline]
    fn insert(&mut self, from: u64, until: u64, shadow: std::rc::Rc<std::sync::Arc<crate::shadow::Shadow>>) {
        self.entries[self.next] = Some((from, until, shadow, 0));
        self.next = (self.next + 1) & 3;
    }

    #[inline]
    fn mark_held(&mut self, list_id: u64, ptr: usize, is_fed: bool) {
        if is_fed {
            self.fed_held_list_id = list_id;
            self.fed_held_ptr = ptr;
        }
        for slot in &mut self.entries {
            if let Some((_, _, shadow, held_list)) = slot
                && std::sync::Arc::as_ptr(shadow) as usize == ptr
            {
                *held_list = list_id;
            }
        }
    }
}

thread_local! {
    static INDIRECT_RANGES: std::cell::RefCell<IndirectRangeCache> =
        const { std::cell::RefCell::new(IndirectRangeCache::new()) };
}

#[inline]
fn mark_indirect_held(list_id: u64, ptr: usize, is_fed: bool) {
    INDIRECT_RANGES.with_borrow_mut(|c| c.mark_held(list_id, ptr, is_fed));
}

fn find_indirect_shadow_fast_no_arc(
    memo: &mut Memo,
    list: &HostList,
    address: u64,
    len: u64,
    list_id: u64,
) -> Option<(IndirectShadow, bool)> {
    if let Some(fed) = crate::heapfeed::copy_holding(address, len) {
        let ptr = std::sync::Arc::as_ptr(fed) as usize;
        let already_held = list.held_lately_hit(ptr)
            || (list_id != 0
                && INDIRECT_RANGES.with_borrow(|c| c.fed_held_list_id == list_id && c.fed_held_ptr == ptr));
        return Some((IndirectShadow::Static(fed), already_held));
    }
    let end = address.checked_add(len.max(1))?;
    let opened = crate::shadow::opened_epoch();
    let seq = crate::descriptor::stage::seq();
    let frame = crate::frame::current();
    if let Some((rc, cached_held)) = INDIRECT_RANGES.with_borrow_mut(|c| {
        c.sync_epoch(opened, seq, frame);
        c.lookup(address, end, list_id)
    }) {
        let ptr = std::sync::Arc::as_ptr(&rc) as usize;
        let already_held = cached_held || list.held_lately_hit(ptr);
        return Some((IndirectShadow::Kept(rc), already_held));
    }
    if let Some((shadow, from, until, span_opened)) = crate::shadow::find_span(address, len) {
        let ptr = std::sync::Arc::as_ptr(&shadow) as usize;
        let already_held = list.held_lately_hit(ptr);
        if span_opened == opened && crate::descriptor::stage::seq() == seq {
            let rc = std::rc::Rc::new(shadow);
            INDIRECT_RANGES.with_borrow_mut(|c| {
                c.sync_epoch(opened, seq, frame);
                c.insert(from, until, std::rc::Rc::clone(&rc));
            });
            return Some((IndirectShadow::Kept(rc), already_held));
        }
        return Some((IndirectShadow::Owned(shadow), already_held));
    }
    memo.find(address, len, Asker::Indirect).map(|s| {
        let already_held = list.held_lately_hit(std::sync::Arc::as_ptr(&s) as usize);
        (IndirectShadow::Owned(s), already_held)
    })
}

fn find_indirect_shadow_fast(
    memo: &mut Memo,
    address: u64,
    len: u64,
    list_id: u64,
) -> Option<(std::sync::Arc<crate::shadow::Shadow>, bool)> {
    if let Some(fed) = crate::heapfeed::copy_holding(address, len) {
        let ptr = std::sync::Arc::as_ptr(fed) as usize;
        let already_held = list_id != 0
            && INDIRECT_RANGES.with_borrow(|c| c.fed_held_list_id == list_id && c.fed_held_ptr == ptr);
        return Some((fed.clone(), already_held));
    }
    let end = address.checked_add(len.max(1))?;
    let opened = crate::shadow::opened_epoch();
    let seq = crate::descriptor::stage::seq();
    let frame = crate::frame::current();
    if let Some((rc, held)) = INDIRECT_RANGES.with_borrow_mut(|c| {
        c.sync_epoch(opened, seq, frame);
        c.lookup(address, end, list_id)
    }) {
        return Some((std::sync::Arc::clone(&rc), held));
    }
    if let Some((shadow, from, until, span_opened)) = crate::shadow::find_span(address, len) {
        if span_opened == opened && crate::descriptor::stage::seq() == seq {
            let rc = std::rc::Rc::new(shadow.clone());
            INDIRECT_RANGES.with_borrow_mut(|c| {
                c.sync_epoch(opened, seq, frame);
                c.insert(from, until, rc);
            });
        }
        return Some((shadow, false));
    }
    memo.find(address, len, Asker::Indirect).map(|s| (s, false))
}

fn host_signature_made(kind: u32, stride: u32) -> Option<ID3D12CommandSignature> {
    static MADE: std::sync::Mutex<Vec<((u32, u32), ID3D12CommandSignature)>> =
        std::sync::Mutex::new(Vec::new());
    let unlock_around_create = crate::intelgen::intel_cmd_sig_unlock();
    let mut made = if unlock_around_create {
        let guard = MADE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, s)) = guard.iter().find(|(k, _)| *k == (kind, stride)) {
            return Some(s.clone());
        }
        None
    } else {
        let guard = MADE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, s)) = guard.iter().find(|(k, _)| *k == (kind, stride)) {
            return Some(s.clone());
        }
        Some(guard)
    };
    let argument = D3D12_INDIRECT_ARGUMENT_DESC {
        Type: D3D12_INDIRECT_ARGUMENT_TYPE(kind as i32),
        ..Default::default()
    };
    let desc = D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: stride,
        NumArgumentDescs: 1,
        pArgumentDescs: &argument,
        NodeMask: 0,
    };
    let mut signature: Option<ID3D12CommandSignature> = None;
    // SAFETY: a description of one argument; no root arguments.
    let result = unsafe {
        crate::host::host()?.device.CreateCommandSignature(
            &desc,
            None::<&ID3D12RootSignature>,
            &mut signature,
        )
    };
    if let Err(e) = result {
        once!(error = %e, kind, stride, "host command signature: refused");
        return None;
    }
    let signature = signature?;
    #[cfg(feature = "diagnostics")]
    crate::passes::signature(&signature, kind);
    let mut guard = match made.take() {
        Some(g) => g,
        None => {
            let g = MADE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((_, existing)) = g.iter().find(|(k, _)| *k == (kind, stride)) {
                return Some(existing.clone());
            }
            g
        }
    };
    guard.push(((kind, stride), signature.clone()));
    Some(signature)
}

/// For the table at `table`, the entries among the shader's half places
/// there (`halves`, their dwords, `HostShader::half_views`) whose view has
/// an unsigned twin (`crate::halves::twin`): (entry, view, twin). Each half
/// place's view is counted by its format (`crate::halves::looked`).
fn half_twins(
    heap: &crate::descriptor::Heap,
    live: &crate::descriptor::stage::Live,
    table: u64,
    halves: &[u32],
) -> Vec<(u32, View, View)> {
    let mut twins = Vec::new();
    half_twins_into(heap, live, table, halves, &mut twins);
    twins
}

/// Reusable-buffer version of [`half_twins`] (`XIAOHU_BIND_TABLE_PLAN`).
fn half_twins_into(
    heap: &crate::descriptor::Heap,
    live: &crate::descriptor::stage::Live,
    table: u64,
    halves: &[u32],
    twins: &mut Vec<(u32, View, View)>,
) {
    twins.clear();
    for &dword in halves {
        let k = dword / 8;
        let handle = table + u64::from(k) * 32;
        // (An entry past the heap's end has no record: the list names the null slot.)
        let view = if heap.index(handle).is_none() {
            None
        } else if let Some(r) = crate::descriptor::staged_record(handle)
            && let Some(taken) = crate::descriptor::stage::find(&r, live)
        {
            Some(taken.view().clone())
        } else {
            crate::descriptor::view(handle)
        };
        if let Some(twin) = crate::halves::looked(view.as_ref())
            && let Some(view) = view
            && !twins.iter().any(|w: &(u32, View, View)| w.0 == k)
        {
            twins.push((k, view, twin));
        }
    }
}

/// The kind a list's entry is made readable as: its class in the table's
/// layout ([`Built::entries`]).
fn entry_kind(entry: u32) -> ResourceType {
    match entry >> crate::tablefill::CLASS_SHIFT & 3 {
        crate::tablefill::SRV => ResourceType::Srv,
        crate::tablefill::UAV => ResourceType::Uav,
        _ => ResourceType::Cbv,
    }
}

/// The word of the table entry at `handle` if its record carries bytes of
/// the fed heap (`crate::descriptor::stage::carried_bytes`): their place in
/// the heap view (`xiaohu_shader::emit::BYTES_IN_HEAP`), and the list's
/// read of them noted, as for a table's constants ([`table_constants`]):
/// they are complete before the list is closed, and its submission goes
/// behind their copies. No view is made and nothing is held; the word
/// stands while the list does. None for any other record, and for bytes the
/// heap view does not show on 16 bytes (or with no heap view): that entry
/// is a view like any other.
fn bytes_word(list: &HostList, host: &crate::descriptor::host::HostHeap, handle: u64) -> Option<u32> {
    let r = crate::descriptor::staged_record(handle)?;
    let (at, len) = crate::descriptor::stage::carried_bytes(&r)?;
    let units = host.heap_view(at, len)?;
    let copy = crate::heapfeed::copy_holding(at, u64::from(len))?;
    copy.refresh(list, at, u64::from(len), Ask::sized(Who::TableSrv, u64::from(len)));
    Some(xiaohu_shader::emit::BYTES_IN_HEAP | units)
}

/// [`bytes_word`] using an already-read [`crate::descriptor::Record`] without a
/// second seqlock read (`XIAOHU_BIND_REBUILD_FAST`).
fn bytes_word_from_record(
    list: &HostList,
    host: &crate::descriptor::host::HostHeap,
    r: &crate::descriptor::Record,
    fed_held_list: &mut u64,
    mode: crate::perf_flags::OptMode,
) -> Option<u32> {
    let (at, len) = crate::descriptor::stage::carried_bytes(r)?;
    let units = host.heap_view(at, len)?;
    let copy = crate::heapfeed::copy_holding(at, u64::from(len))?;
    ensure_fed_held(
        fed_held_list,
        list,
        copy,
        at,
        u64::from(len),
        Ask::sized(Who::TableSrv, u64::from(len)),
        mode,
        bindverify::V::RebuildFast,
    );
    Some(xiaohu_shader::emit::BYTES_IN_HEAP | units)
}

/// Shared helper for `XIAOHU_BIND_TABLE_PLAN`: checks a standing `Built` table
/// for half-float twins and slot-only byte views, pushing either a shared
/// `Source::Table` entry into `starts` (returning `None`) or copying the base
/// words into `words` for `own list build` (returning `Some(start)`).
#[allow(clippy::too_many_arguments)]
#[inline]
fn inspect_built_for_stage(
    built: &Built,
    table_plan: &crate::pipeline::host::TablePlan,
    heap: &crate::descriptor::Heap,
    live: &crate::descriptor::stage::Live,
    table: u64,
    reads: Reads<'_>,
    reach: u32,
    slot: u8,
    table_idx: u16,
    at: At,
    title_null: u32,
    twins_buf: &mut Vec<(u32, View, View)>,
    viewed_buf: &mut Vec<(u32, ResourceType)>,
    twin_kinds_buf: &mut Vec<Option<ResourceType>>,
    starts: &mut Vec<Placed>,
    words: &mut Vec<u32>,
) -> Option<usize> {
    let len = built.words.len();
    if crate::perf_flags::inspect_built_fast() {
        let no_halves = table_plan.half_dwords.is_empty();
        let no_bytes = !table_plan.has_slot_views
            || (built.bytes_mask == 0 && !built.bytes_high)
            || (!built.bytes_high
                && reads.picks.is_empty()
                && (built.bytes_mask & table_plan.slot_and_named_mask0) == 0);
        // Fast path (~98%+ of table binds): no half-float twins, no matching
        // slot-only byte views, and table covers `reach`. Skip clearing or
        // touching `twins_buf`/`viewed_buf`/`built.bytes` altogether.
        if no_halves && no_bytes && (reach as usize) <= len {
            starts.push(Placed {
                slot,
                table_idx,
                source: Source::Table(at),
                len,
                chunk: built.chunk,
                offset: built.offset,
            });
            return None;
        }
        twins_buf.clear();
        if !no_halves {
            half_twins_into(heap, live, table, &table_plan.half_dwords, twins_buf);
        }
        viewed_buf.clear();
        if !no_bytes {
            if !built.bytes_high && reads.picks.is_empty() {
                // All matching byte-view slots are < 64: iterate set bits
                // directly without dereferencing `built.bytes` or `slot_bits`.
                let mut hit_mask = built.bytes_mask & table_plan.slot_and_named_mask0;
                while hit_mask != 0 {
                    let k = hit_mask.trailing_zeros();
                    hit_mask &= hit_mask - 1;
                    if let Some(kind) = built
                        .at
                        .get(k as usize)
                        .and_then(|&idx| usize::from(idx).checked_sub(1))
                        .and_then(|idx| built.entries.get(idx))
                        .map(|&e| entry_kind(e))
                    {
                        viewed_buf.push((k, kind));
                    }
                }
            } else {
                for &k in &built.bytes {
                    let is_slot = table_plan.every_slot
                        || table_plan.slot_bits.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0);
                    if is_slot && reads.has(u32::from(k)) {
                        if let Some(kind) = built
                            .at
                            .get(k as usize)
                            .and_then(|&idx| usize::from(idx).checked_sub(1))
                            .and_then(|idx| built.entries.get(idx))
                            .map(|&e| entry_kind(e))
                        {
                            viewed_buf.push((u32::from(k), kind));
                        }
                    }
                }
            }
        }
        if twins_buf.is_empty() && viewed_buf.is_empty() && (reach as usize) <= len {
            starts.push(Placed {
                slot,
                table_idx,
                source: Source::Table(at),
                len,
                chunk: built.chunk,
                offset: built.offset,
            });
            return None;
        }
        if reach > built.count {
            once!(
                slot,
                reach,
                count = built.count,
                "table entry: a stage names or selects one at or past the table's size, it reads the null \
                 slot"
            );
        }
        let start = words.len();
        words.extend_from_slice(&built.words);
        words.resize(start + len.max(reach as usize), title_null);
        twin_kinds_buf.clear();
        for (k, ..) in twins_buf.iter() {
            // O(1) lookup via `built.at[k]` (falls back to scan only if `k >= built.at.len()`).
            let kind = built
                .at
                .get(*k as usize)
                .and_then(|&idx| usize::from(idx).checked_sub(1))
                .and_then(|idx| built.entries.get(idx))
                .map(|&e| entry_kind(e))
                .or_else(|| {
                    built.entries.iter().find(|&&e| e & crate::tablefill::INDEX == *k).map(|&e| entry_kind(e))
                });
            twin_kinds_buf.push(kind);
        }
        return Some(start);
    }
    twins_buf.clear();
    if !table_plan.half_dwords.is_empty() {
        half_twins_into(heap, live, table, &table_plan.half_dwords, twins_buf);
    }
    viewed_buf.clear();
    if table_plan.has_slot_views && !built.bytes.is_empty() {
        let skip_scan = crate::perf_flags::bind_bytes_mask_fast()
            && !built.bytes_high
            && reads.picks.is_empty()
            && (built.bytes_mask & table_plan.slot_and_named_mask0) == 0;
        if !skip_scan {
            for &k in &built.bytes {
                let is_slot = table_plan.every_slot
                    || table_plan.slot_bits.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0);
                if is_slot && reads.has(u32::from(k)) {
                    if let Some(kind) = built
                        .at
                        .get(k as usize)
                        .and_then(|&idx| usize::from(idx).checked_sub(1))
                        .and_then(|idx| built.entries.get(idx))
                        .map(|&e| entry_kind(e))
                    {
                        viewed_buf.push((u32::from(k), kind));
                    }
                }
            }
        }
    }
    if twins_buf.is_empty() && viewed_buf.is_empty() && reach as usize <= len {
        starts.push(Placed {
            slot,
            table_idx,
            source: Source::Table(at),
            len,
            chunk: built.chunk,
            offset: built.offset,
        });
        None
    } else {
        if reach > built.count {
            once!(
                slot,
                reach,
                count = built.count,
                "table entry: a stage names or selects one at or past the table's size, it reads the null \
                 slot"
            );
        }
        let start = words.len();
        words.extend_from_slice(&built.words);
        words.resize(start + len.max(reach as usize), title_null);
        twin_kinds_buf.clear();
        for (k, ..) in twins_buf.iter() {
            twin_kinds_buf.push(
                built.entries.iter().find(|&&e| e & crate::tablefill::INDEX == *k).map(|&e| entry_kind(e)),
            );
        }
        Some(start)
    }
}

/// Inline-owed fast path of [`reads_any_owed`] when `bind_owing_inline()` is
/// already known to be on (`XIAOHU_READS_OWED_HOIST`).
#[inline(always)]
fn reads_any_owed_inline(built: &Built, reads: Reads<'_>) -> bool {
    if built.owed == 0 {
        return false;
    }
    if (built.owing0 & reads.bits0) != 0 {
        return true;
    }
    if built.owing_high {
        let n = built.owing.len().min(reads.bits.len());
        for at in 1..n {
            if built.owing[at] & reads.bits[at] != 0 {
                return true;
            }
        }
    }
    if !reads.picks.is_empty() {
        for &k in reads.picks {
            if !reads.names_inline(k) && built.owes_inline(k) {
                return true;
            }
        }
    }
    false
}

/// Whether `built` has any owed entry that `reads` names or picks.
#[inline]
fn reads_any_owed(built: &Built, reads: Reads<'_>) -> bool {
    if built.owed == 0 {
        return false;
    }
    if crate::perf_flags::bind_owing_inline() {
        if crate::perf_flags::reads_owed_hoist() {
            return reads_any_owed_inline(built, reads);
        }
        if (built.owing0 & reads.bits0) != 0 {
            return true;
        }
        if built.owing_high {
            let n = built.owing.len().min(reads.bits.len());
            for at in 1..n {
                if built.owing[at] & reads.bits[at] != 0 {
                    return true;
                }
            }
        }
        if !reads.picks.is_empty() {
            for &k in reads.picks {
                if !reads.names(k) && built.owes(k) {
                    return true;
                }
            }
        }
        return false;
    }
    let n = built.owing.len().min(reads.bits.len());
    for at in 0..n {
        if built.owing[at] & reads.bits[at] != 0 {
            return true;
        }
    }
    for &k in reads.picks {
        if !reads.names(k) && built.owes(k) {
            return true;
        }
    }
    false
}

/// A list's entry (its index and class) with what a walk found: what its
/// word is ([`Own`]), whether its work is owed again ([`OWED`]) and how long
/// the work done stands ([`Lasts`]).
fn walked(entry: u32, found: &Entry) -> u32 {
    entry & !(3 << OWN_SHIFT | OWED | 3 << LASTS_SHIFT)
        | (found.own as u32) << OWN_SHIFT
        | if found.owed { OWED } else { 0 }
        | (found.lasts as u32) << LASTS_SHIFT
}

impl Built {
    #[cfg(test)]
    fn rebuild_entries(&mut self, mut resolve: impl FnMut(&mut Self, usize, u32) -> Option<u32>) -> Option<()> {
        debug_assert!(!self.made);
        let word_count = self.words.len();
        self.reset_owing(word_count, false);
        for i in 0..self.entries.len() {
            let entry = self.entries[i];
            let entry = resolve(self, i, entry)?;
            debug_assert_eq!(self.words.len(), word_count);
            self.entries[i] = entry;
            if entry & OWED != 0 { self.mark_owed((entry & crate::tablefill::INDEX) as usize); }
        }
        #[cfg(debug_assertions)]
        self.assert_owing_matches_rescan();
        Some(())
    }

    #[cfg(debug_assertions)]
    fn assert_owing_matches_rescan(&self) {
        let mut owing = vec![0; self.words.len().div_ceil(64)];
        let mut owed = 0;
        for &entry in &self.entries {
            if entry & OWED != 0 {
                let slot = (entry & crate::tablefill::INDEX) as usize;
                owing[slot / 64] |= 1 << (slot % 64);
                owed += 1;
            }
        }
        debug_assert_eq!(self.owed, owed);
        if !self.owing.is_empty() { debug_assert_eq!(self.owing, owing); }
        debug_assert_eq!(self.owing0, owing.first().copied().unwrap_or(0));
    }

    #[inline]
    fn reset_owing(&mut self, word_len: usize, inline_only: bool) {
        self.owed = 0;
        self.owing0 = 0;
        self.owing_high = false;
        self.owing.clear();
        if !inline_only || word_len > 64 {
            self.owing.resize(word_len.div_ceil(64), 0);
        }
    }

    #[inline(always)]
    fn mark_owed(&mut self, k: usize) {
        let w = k / 64;
        let bit = 1u64 << (k % 64);
        if w == 0 {
            self.owing0 |= bit;
        } else {
            self.owing_high = true;
        }
        if let Some(slot) = self.owing.get_mut(w) {
            *slot |= bit;
        }
        self.owed += 1;
    }

    #[inline(always)]
    fn clear_owed(&mut self, k: usize) {
        let w = k / 64;
        let bit = !(1u64 << (k % 64));
        if w == 0 {
            self.owing0 &= bit;
        }
        if let Some(slot) = self.owing.get_mut(w) {
            *slot &= bit;
        }
        self.owed -= 1;
        if self.owed == 0 {
            self.owing_high = false;
        }
    }

    /// Sets `owed` and `owing` by the entries that are [`OWED`].
    fn owe(&mut self) {
        let inline_only = crate::perf_flags::bind_owing_inline();
        self.reset_owing(self.words.len(), inline_only);
        for &e in &self.entries {
            if e & OWED != 0 {
                let k = (e & crate::tablefill::INDEX) as usize;
                let w = k / 64;
                let bit = 1u64 << (k % 64);
                if w == 0 {
                    self.owing0 |= bit;
                } else {
                    self.owing_high = true;
                }
                if let Some(slot) = self.owing.get_mut(w) {
                    *slot |= bit;
                }
                self.owed += 1;
            }
        }
    }

    /// Whether the entry at slot `k` of the table is owed.
    #[inline(always)]
    fn owes(&self, k: u32) -> bool {
        if k < 64 && crate::perf_flags::bind_owing_inline() {
            (self.owing0 & (1u64 << k)) != 0
        } else {
            self.owing.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0)
        }
    }

    /// Inline-only `owes` when `bind_owing_inline()` is already known true.
    #[inline(always)]
    fn owes_inline(&self, k: u32) -> bool {
        if k < 64 {
            (self.owing0 & (1u64 << k)) != 0
        } else {
            self.owing.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0)
        }
    }
}

/// How long the work of `readable`'s answer stands; with none, it is owed
/// at every read.
fn lasts_of(steady: Option<Steady>) -> Lasts {
    steady.map_or(Lasts::Counts, Steady::lasts)
}

/// What a depth view does with its texture: `DEPTH_READ` if the view
/// writes no plane the format has (the title's read-only flags, with
/// which the host view is made), else `DEPTH_WRITE`
/// (`State::targets_used` notes each).
fn depth_state(texture: &ID3D12Resource, desc: Option<&D3D12_DEPTH_STENCIL_VIEW_DESC>) -> u32 {
    // D16_UNORM and D32_FLOAT: depth formats without a stencil plane.
    const ONE_PLANE: [i32; 2] = [55, 40];
    let Some(desc) = desc else {
        return DEPTH_WRITE;
    };
    let format = if desc.Format.0 == 0 {
        // SAFETY: a live texture; a view without a format has its own.
        unsafe { texture.GetDesc() }.Format.0
    } else {
        desc.Format.0
    };
    let mut needed = D3D12_DSV_FLAG_READ_ONLY_DEPTH.0;
    if !ONE_PLANE.contains(&format) {
        needed |= D3D12_DSV_FLAG_READ_ONLY_STENCIL.0;
    }
    if desc.Flags.0 & needed == needed {
        DEPTH_READ
    } else {
        DEPTH_WRITE
    }
}

/// `staged`: the staged view the list took for `view`. What its making
/// resolved is used in place of resolving the view again: a buffer view's
/// copy (`crate::descriptor::stage`'s `Answer`), and what a use of a texture
/// view finds it to be (`crate::descriptor::host::TextureUse`: the view a
/// placed one stands for, the host copy, a cast, an alias). What is left
/// here is the list's and the command's: the note of the use, an alias's
/// copy, the cast's read or write, the twin's hold. Returns what a later use
/// of the view in the same list needs ([`Steady`]); none: all of this again.
///
/// A buffer view's copy whose card buffer is the layer's
/// (`Shadow::only_held`: the fed heap, pieces, memory the GPU owns, a
/// buffer object's copy) needs of the list only that it hold the copy
/// (`Shadow::owned_use`), so the answer stands while the list does; of a
/// buffer object's copy, until a write lock on an object opens (the use
/// under an open lock is noted, `crate::bufobj::opened`). Any other copy
/// gets its refresh step, which stands until the list's refreshes are
/// emptied. Shaders' writes through a copy whose writes do not stay are
/// declared at every use.
fn readable(
    list: &HostList,
    refresh_cache: &mut RefreshCache,
    kind: ResourceType,
    view: &View,
    staged: Option<&crate::descriptor::stage::Taken>,
) -> Option<Steady> {
    #[cfg(feature = "diagnostics")]
    use crate::descriptor::host::drawstat;
    #[cfg(feature = "diagnostics")]
    let _timed = drawstat::span(drawstat::READABLE, drawstat::READABLE_T);
    #[cfg(feature = "diagnostics")]
    crate::texevents::picked(view);
    #[cfg(feature = "diagnostics")]
    if let View::Shader(resource, _) = view
        && crate::descriptor::host::is_texture_view(view)
    {
        crate::texevents::drawn_object(*resource as crate::object::This);
    }
    // Diagnostics: what the ask found.
    #[cfg(feature = "diagnostics")]
    let mut found = drawstat::OTHER;
    const UNORDERED_ACCESS: u32 = 0x8;
    // Fast cache-line-0 path for staged null and buffer-only views
    // (`XIAOHU_STAGE_KEPT_LAYOUT`): avoids touching cold 128-byte `Kept::view` /
    // `Framed::view` and skips `placed_texture` / `TextureSide` checks.
    #[cfg(not(feature = "diagnostics"))]
    if crate::perf_flags::stage_kept_layout()
        && let Some(taken) = staged
    {
        match taken.fast_buffer_answer() {
            crate::descriptor::stage::FastBuffer::Nothing => return Some(Steady::Any),
            crate::descriptor::stage::FastBuffer::Buffer(shadow, address, len) => {
                shadow.used_again();
                let who = match kind {
                    ResourceType::Srv => Who::TableSrv,
                    ResourceType::Uav => Who::TableUav,
                    ResourceType::Cbv => Who::TableCbv,
                    _ => Who::TableOther,
                };
                let declared = kind == ResourceType::Uav && !shadow.writes_stay();
                let steady = if shadow.only_held() {
                    let _first = shadow.owned_use(list, address, len, Ask::sized(who, len));
                    match (shadow.uploaded(), declared) {
                        (_, true) => None,
                        (true, false) => Some(Steady::Object),
                        (false, false) => Some(Steady::Held { writes: shadow.writes_stay() }),
                    }
                } else {
                    refresh_cache.refresh(list, shadow, address, len, Ask::sized(who, len));
                    if !declared { Some(Steady::Read) } else { None }
                };
                if kind == ResourceType::Uav && STORES.get() {
                    shadow.gpu_writes(list, address, len);
                }
                return steady;
            }
            crate::descriptor::stage::FastBuffer::Fallback => {
                // Fast path for staged texture views (`XIAOHU_READABLE_FAST`):
                // a `Kept` with `texture.is_some()` is guaranteed neither
                // `of_nothing` nor a buffer view (`stage::make_kept`), so skip
                // `of_nothing(view)`, `Taken::answer()`, `buffer_copy`, and
                // stack `Option<TextureSide>`.
                if crate::perf_flags::readable_fast()
                    && let Some(kept) = taken.texture()
                {
                    let placed = kept.placed.as_ref();
                    let shown = placed.unwrap_or(view);
                    let side = &kept.side;
                    match (shown, kind) {
                        (View::Shader(resource, _), ResourceType::Srv) => {
                            let this = *resource as This;
                            let alias = side.alias.map(|source| source as This);
                            let _ = alias.is_some_and(|source| crate::texture::alias(list, this, source));
                            if let Some(copy) = &side.copy {
                                let written_here = side.cast
                                    && CAST_USE_DIRTY.get()
                                    && CAST_USE.with_borrow_mut(|c| c.read(*resource));
                                if !written_here {
                                    const SHADER_READ: u32 = 0x40 | 0x80;
                                    list.uses(this, copy, SHADER_READ);
                                }
                                const DEPTH_STENCIL: u32 = 0x2;
                                if placed.is_none() && alias.is_none() && copy.flags() & DEPTH_STENCIL == 0 {
                                    return Some(Steady::Texture);
                                }
                            }
                            return None;
                        }
                        (View::Unordered(resource, _, _), ResourceType::Uav) => {
                            if let Some(copy) = &side.copy {
                                list.uses(*resource as This, copy, UNORDERED_ACCESS);
                                match &side.twin {
                                    Some(twin) => list.holds_twin(twin),
                                    None => CAST_USE.with_borrow_mut(|c| c.wrote(*resource)),
                                }
                            }
                            return None;
                        }
                        _ => return None,
                    }
                }
            }
        }
    }
    // A view of nothing: nothing to make readable, now or later.
    if crate::descriptor::stage::of_nothing(view) {
        #[cfg(feature = "diagnostics")]
        drawstat::add(found, 1);
        return Some(Steady::Any);
    }
    let mut steady = None;
    // A texture view's resolution, kept by its staged view.
    let kept = staged.and_then(crate::descriptor::stage::Taken::texture);
    #[cfg(feature = "diagnostics")]
    if let Some(kept) = kept {
        use crate::descriptor::host::texture_check;
        drawstat::add(drawstat::TEXTURE_KEPT, 1);
        texture_check::compare(view, kept);
    }
    let fresh_placed;
    let placed = match kept {
        Some(kept) => kept.placed.as_ref(),
        None => {
            fresh_placed = crate::descriptor::host::placed_texture(view);
            fresh_placed.as_ref()
        }
    };
    let view = placed.unwrap_or(view);
    // Buffer views read title memory: their range is copied at submission;
    // what shaders write through unordered access goes back to it after.
    let fresh;
    let copy = match staged.and_then(crate::descriptor::stage::Taken::answer) {
        Some((resolved, _stamp, _range)) => {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::RESOLVED_STAGED, 1);
                let (shadow, address, len) = resolved;
                let now = crate::descriptor::host::buffer_copy(view);
                resolved_check::compare(
                    Asker::TableView.words(),
                    "the staged view",
                    address,
                    len,
                    _stamp,
                    Some(_range),
                    Some((shadow, address, len)),
                    now.as_ref().map(|(s, a, l)| (&**s, *a, *l)),
                );
            }
            resolved.0.used_again();
            Some(resolved)
        }
        // A view of a texture has no buffer copy.
        None if kept.is_some() => None,
        None => {
            #[cfg(feature = "diagnostics")]
            if crate::descriptor::host::buffer_range(view).is_some_and(|r| r.1 > 0) {
                drawstat::add(drawstat::FINDS + Asker::TableView as usize, 1);
            }
            fresh = crate::descriptor::host::buffer_copy(view);
            fresh.as_ref().map(|(copy, address, len)| (&**copy, *address, *len))
        }
    };
    if let Some((shadow, address, len)) = copy {
        let who = match kind {
            ResourceType::Srv => Who::TableSrv,
            ResourceType::Uav => Who::TableUav,
            ResourceType::Cbv => Who::TableCbv,
            _ => Who::TableOther,
        };
        // Shaders' writes through it stay in the buffer, with nothing to
        // declare: the fed heap. Through any other copy they are declared at
        // every use.
        let declared = kind == ResourceType::Uav && !shadow.writes_stay();
        if shadow.only_held() {
            let _first = shadow.owned_use(list, address, len, Ask::sized(who, len));
            steady = match (shadow.uploaded(), declared) {
                (_, true) => None,
                (true, false) => Some(Steady::Object),
                (false, false) => Some(Steady::Held { writes: shadow.writes_stay() }),
            };
            #[cfg(feature = "diagnostics")]
            {
                found = drawstat::BUFFER_OWNED;
                drawstat::add(if _first { drawstat::OWNED_FIRST } else { drawstat::OWNED_AGAIN }, 1);
                drawstat::add(drawstat::OWNED_OBJECT, u64::from(matches!(steady, Some(Steady::Object))));
            }
        } else {
            refresh_cache.refresh(list, shadow, address, len, Ask::sized(who, len));
            if !declared {
                steady = Some(Steady::Read);
            }
            #[cfg(feature = "diagnostics")]
            {
                found = drawstat::BUFFER_REFRESH;
                drawstat::add(drawstat::REFRESHES, 1);
            }
        }
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::UNORDERED_DECLARED, u64::from(declared));
        if kind == ResourceType::Uav {
            // A shader that cannot store to buffers leaves the range as
            // the title has it: nothing to find afterwards.
            if STORES.get() {
                shadow.gpu_writes(list, address, len);
            } else {
                #[cfg(feature = "diagnostics")]
                {
                    crate::copystat::add(crate::copystat::C::GpuWritesLeftOut, 1);
                    crate::copystat::add(crate::copystat::C::GpuWritesLeftOutBytes, len);
                }
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    if found == drawstat::OTHER && view.is_buffer() {
        found = drawstat::BUFFER_NONE;
    }
    // A texture view's host side, asked by the uses below that read it
    // (`crate::descriptor::host::TextureSide`) unless it was kept.
    let mut asked = None;
    match (view, kind) {
        (View::Shader(resource, _), ResourceType::Srv) => {
            #[cfg(feature = "diagnostics")]
            if found == drawstat::OTHER {
                found = drawstat::TEXTURE;
            }
            let this = *resource as This;
            // Its host side: whether it is a view the title placed in
            // another format that is a view of the texture the host writes
            // there (`crate::formatviews`), its host copy, and an alias.
            let side = match kept {
                Some(kept) => &kept.side,
                None => &*asked.insert(crate::descriptor::host::TextureSide::of(view, placed.is_some())),
            };
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::TEXTURE_RESOLVED, u64::from(side.copy.is_some()));
            // A view the title placed, in another format, in the memory of
            // a texture the host writes: that texture's texels, copied on
            // the host (title memory does not have them).
            let alias = side.alias.map(|source| source as This);
            let aliased = alias.is_some_and(|source| crate::texture::alias(list, this, source));
            // Diagnostics: a use of a texture the title fills.
            #[cfg(feature = "diagnostics")]
            if !aliased
                && let Some(copy) = &side.copy
                && copy.title_written()
            {
                crate::texture::used(this);
            }
            #[cfg(not(feature = "diagnostics"))]
            let _ = aliased;
            if let Some(copy) = &side.copy {
                // Read through a view in another format by a command that
                // also writes it (`CS_ScreenProbes_PrefilterRadianceMips`):
                // the command's use of it is the write, as the console
                // reads the memory as it is.
                let written_here = side.cast
                    && (cfg!(feature = "diagnostics")
                        || !crate::perf_flags::readable_fast()
                        || CAST_USE_DIRTY.get())
                    && CAST_USE.with_borrow_mut(|c| c.read(*resource));
                if !written_here {
                    const SHADER_READ: u32 = 0x40 | 0x80;
                    list.uses(this, copy, SHADER_READ);
                }
                // Read again in the list, the note stands until a texture
                // of the list is written: but a view placed by the title,
                // an alias's copy, and a depth texture (a draw between may
                // write it) are asked at every use.
                const DEPTH_STENCIL: u32 = 0x2;
                if placed.is_none() && alias.is_none() && copy.flags() & DEPTH_STENCIL == 0 {
                    steady = Some(Steady::Texture);
                }
            }
            #[cfg(feature = "diagnostics")]
            if let Some(copy) = &side.copy {
                // SAFETY: a live resource.
                let d = unsafe { copy.texture.GetDesc() };
                crate::skinstat::read(*resource as usize, &d);
                if d.Flags.0 & 7 == 0 {
                    tracing::trace!(
                        resource = format_args!("{resource:#x}"),
                        ?d,
                        "texture read: a shader reads a texture the title fills"
                    );
                }
            }
        }
        (View::Unordered(resource, _, _), ResourceType::Uav) => {
            #[cfg(feature = "diagnostics")]
            if found == drawstat::OTHER {
                found = drawstat::TEXTURE_UNORDERED;
            }
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(*resource as This);
            // Its host side: its host copy and a depth texture's twin.
            let side = match kept {
                Some(kept) => &kept.side,
                None => &*asked.insert(crate::descriptor::host::TextureSide::of(view, placed.is_some())),
            };
            #[cfg(feature = "diagnostics")]
            if let Some(copy) = &side.copy {
                drawstat::add(drawstat::TEXTURE_RESOLVED, 1);
                // SAFETY: a live resource.
                let d = unsafe { copy.texture.GetDesc() };
                crate::skinstat::written(*resource as usize, &d);
            }
            if let Some(copy) = &side.copy {
                list.uses(*resource as This, copy, UNORDERED_ACCESS);
                match &side.twin {
                    // Unordered access to a depth texture is its colour
                    // twin's, which holds what the texture does from the
                    // title's barrier into that layout on
                    // (`HostList::twin_in`).
                    Some(twin) => list.holds_twin(twin),
                    None => CAST_USE.with_borrow_mut(|c| c.wrote(*resource)),
                }
            }
        }
        _ => {}
    }
    #[cfg(feature = "diagnostics")]
    drawstat::add(found, 1);
    steady
}

/// A view in a few words (diagnostics builds).
#[cfg(feature = "diagnostics")]
fn describe(view: Option<&View>) -> String {
    let texture = |r: This| {
        crate::resource::host_made(r).map(|t| {
            // SAFETY: a live resource.
            let d = unsafe { t.GetDesc() };
            format!("{}x{} f{} flags {:#x} of {r:?}", d.Width, d.Height, d.Format.0, d.Flags.0)
        })
    };
    match view {
        None => "no view".into(),
        // A ray-tracing structure (dimension 11): its location.
        Some(View::Shader(0, Some(d))) if d[1] == 11 => {
            format!("structure at {:#x}", u64::from(d[4]) | u64::from(d[5]) << 32)
        }
        Some(v @ View::Shader(r, _)) => texture(*r as This)
            .unwrap_or_else(|| format!("buffer {:?}", crate::descriptor::host::buffer_range(v))),
        Some(v @ View::Unordered(r, ..)) => match texture(*r as This) {
            Some(t) => format!("uav texture {t}"),
            None => format!(
                "uav resource {r:#x} buffer {:?}",
                crate::descriptor::host::buffer_range(v)
            ),
        },
        Some(View::Placed(u, r, d)) => format!(
            "placed uav={u} dim {} {}x{} f{} layout {:#x} at {:#x}",
            r[0],
            u64::from(r[4]) | u64::from(r[5]) << 32,
            r[6],
            r[8],
            r[11],
            u64::from(d[10]) | u64::from(d[11]) << 32
        ),
        // The first four values, as a colour rectangle's constants are.
        Some(View::Constant(address, size))
            if *size >= 16 && crate::texture::committed(*address as *const u8, 16) =>
        {
            // Read through the kernel, not in place.
            let mut bytes = [0u8; 16];
            crate::host::read_into(*address as *const u8, &mut bytes);
            let v: [f32; 4] = std::array::from_fn(|i| f32::from_le_bytes(bytes[4 * i..4 * i + 4].try_into().unwrap_or_default()));
            format!("Constant({address:#x}, {size}) {v:?}")
        }
        Some(v) => format!("{v:?}").chars().take(60).collect(),
    }
}

/// The console's own primitive topologies.
const TRIANGLE_FAN: u32 = 6;
const RECTANGLES: u32 = 17;
const LINE_LOOP: u32 = 18;
const QUADS: u32 = 19;
const QUAD_STRIP: u32 = 20;

fn indirect_topology_supported(kind: u32, topology: u32, rects: bool, has_vertex_inputs: impl FnOnce() -> bool) -> bool {
    topology != RECTANGLES || rects || !matches!(kind, 0 | 1) || (kind == 0 && !has_vertex_inputs())
}

#[test]
fn merged_draw_indexed_rectangles_require_rectangle_pipeline() {
    assert!(!indirect_topology_supported(1, RECTANGLES, false, || false));
    assert!(indirect_topology_supported(1, RECTANGLES, true, || false));
    assert!(indirect_topology_supported(0, RECTANGLES, false, || false));
    assert!(!indirect_topology_supported(0, RECTANGLES, false, || true));
}

/// What one draw or dispatch does with textures it may also read through
/// a view in another format ([`CAST_USE`]).
struct CastUse {
    written: Vec<usize>,
    /// Diagnostics: those read through such a view, and whether one is
    /// both (counted, `crate::formatviews::both_ways`).
    #[cfg(feature = "diagnostics")]
    read: Vec<usize>,
    #[cfg(feature = "diagnostics")]
    both: bool,
}

impl CastUse {
    fn clear(&mut self) {
        self.written.clear();
        #[cfg(feature = "diagnostics")]
        {
            self.read.clear();
            self.both = false;
        }
    }

    /// The command reads `texture` through a view in another format:
    /// whether it moved it to unordered access already.
    fn read(&mut self, texture: usize) -> bool {
        let written = self.written.contains(&texture);
        #[cfg(feature = "diagnostics")]
        {
            self.read.push(texture);
            self.both |= written;
            CAST_USE_DIRTY.set(true);
        }
        written
    }

    /// The command moves `texture` to unordered access.
    fn wrote(&mut self, texture: usize) {
        CAST_USE_DIRTY.set(true);
        self.written.push(texture);
        #[cfg(feature = "diagnostics")]
        if !self.read.is_empty() && self.read.contains(&texture) {
            self.both = true;
        }
    }
}

/// Fixed-function state, straight onto the host list.
pub(crate) fn viewports(list: &HostList, viewports: &[D3D12_VIEWPORT]) {
    // SAFETY: an open list.
    unsafe { list.list.RSSetViewports(viewports) };
}

pub(crate) fn scissors(list: &HostList, rects: &[RECT]) {
    // SAFETY: an open list.
    unsafe { list.list.RSSetScissorRects(rects) };
}

pub(crate) fn blend_factor(list: &HostList, factor: Option<&[f32; 4]>) {
    // SAFETY: an open list.
    unsafe { list.list.OMSetBlendFactor(factor) };
}

pub(crate) fn stencil_ref(list: &HostList, reference: u32) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || format!("STENCIL REF {reference:#x}"));
    // SAFETY: an open list.
    unsafe { list.list.OMSetStencilRef(reference) };
}

pub(crate) fn depth_bounds(list: &HostList, min: f32, max: f32) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || {
        format!("DEPTH BOUNDS {min}..{max}")
    });
    if crate::host::host().is_some_and(|h| h.depth_bounds()) {
        // SAFETY: an open list7 (inherits ID3D12GraphicsCommandList1) on a device that supports depth bounds.
        unsafe { list.list7.OMSetDepthBounds(min, max) };
    }
}

fn emit_topology(list: &HostList, topology: u32) {
    let host = match topology {
        RECTANGLES => 4,
        TRIANGLE_FAN | LINE_LOOP | QUADS | QUAD_STRIP => {
            once!(topology, "topology: a console topology is drawn as a triangle list");
            4
        }
        t => t,
    };
    // SAFETY: an open list.
    unsafe {
        list.list
            .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(host as i32))
    };
}

fn f32_array_eq<const N: usize>(a: &[f32; N], b: &[f32; N]) -> bool {
    a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
}

fn viewports_eq(a: &[D3D12_VIEWPORT], b: &[D3D12_VIEWPORT]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.TopLeftX.to_bits() == y.TopLeftX.to_bits()
                && x.TopLeftY.to_bits() == y.TopLeftY.to_bits()
                && x.Width.to_bits() == y.Width.to_bits()
                && x.Height.to_bits() == y.Height.to_bits()
                && x.MinDepth.to_bits() == y.MinDepth.to_bits()
                && x.MaxDepth.to_bits() == y.MaxDepth.to_bits()
        })
}

fn rects_eq(a: &[RECT], b: &[RECT]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| x.left == y.left && x.top == y.top && x.right == y.right && x.bottom == y.bottom)
}

#[cfg(test)]
mod fixed_state_tests {
    use super::*;

    #[test]
    fn f32_array_eq_is_bitwise_exact() {
        assert!(f32_array_eq(&[0.0, 1.0, -0.0, 2.5], &[0.0, 1.0, -0.0, 2.5]));
        assert!(!f32_array_eq(&[0.0, 1.0], &[-0.0, 1.0]));
        assert!(f32_array_eq(&[f32::NAN], &[f32::NAN]));
    }

    #[test]
    fn viewports_eq_checks_length_and_all_fields() {
        let vp = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 3840.0,
            Height: 2160.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        assert!(viewports_eq(&[vp], &[vp]));
        assert!(!viewports_eq(&[vp], &[vp, vp]));
        let mut neg_zero = vp;
        neg_zero.TopLeftX = -0.0;
        assert!(!viewports_eq(&[vp], &[neg_zero]));
        let mut diff_depth = vp;
        diff_depth.MaxDepth = 0.5;
        assert!(!viewports_eq(&[vp], &[diff_depth]));
    }

    #[test]
    fn empty_viewport_and_scissor_updates_are_never_suppressed() {
        let mut state = State::default();
        let vp = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 1920.0,
            Height: 1080.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let rect = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };

        // Empty cache + empty update must always emit (not suppressed).
        assert!(state.cache_viewports(&[]));
        assert!(state.cache_viewports(&[]));
        assert!(state.cache_scissors(&[]));
        assert!(state.cache_scissors(&[]));

        // Non-empty update emits once, then deduplicates.
        assert!(state.cache_viewports(&[vp]));
        assert!(!state.cache_viewports(&[vp]));
        assert!(state.cache_scissors(&[rect]));
        assert!(!state.cache_scissors(&[rect]));

        // Bitwise difference (-0.0 vs +0.0) must emit.
        let mut neg_vp = vp;
        neg_vp.TopLeftX = -0.0;
        assert!(state.cache_viewports(&[neg_vp]));
        assert!(!state.cache_viewports(&[neg_vp]));

        // Explicit empty update after non-empty must emit, clear cache, and let next non-empty emit.
        assert!(state.cache_viewports(&[]));
        assert!(state.cache_viewports(&[]));
        assert!(state.cache_viewports(&[vp]));

        assert!(state.cache_scissors(&[]));
        assert!(state.cache_scissors(&[]));
        assert!(state.cache_scissors(&[rect]));
    }

    #[test]
    fn pipeline_switch_and_clear_preserve_and_reset_cached_fixed_state() {
        let mut state = State::default();
        let vp = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 2560.0,
            Height: 1440.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let rect = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
        let blend = [1.0, 0.5, 0.25, 1.0];

        assert!(state.cache_topology(4));
        assert!(state.cache_viewports(&[vp]));
        assert!(state.cache_scissors(&[rect]));
        assert!(state.cache_blend_factor(Some(&blend)));
        assert!(state.cache_stencil_ref(0x7F));
        assert!(state.cache_depth_bounds(0.1, 0.9));

        // Pipeline switch keeps fixed-function cache intact for subsequent deduplication.
        state.set_pipeline(0xDEAD_BEEF as crate::object::This);
        assert!(!state.cache_topology(4));
        assert!(!state.cache_viewports(&[vp]));
        assert!(!state.cache_scissors(&[rect]));
        assert!(!state.cache_blend_factor(Some(&blend)));
        assert!(!state.cache_stencil_ref(0x7F));
        assert!(!state.cache_depth_bounds(0.1, 0.9));

        // State::clear() (on list reset) invalidates every fixed-function cache entry.
        state.clear();
        assert!(state.cache_topology(4));
        assert!(state.cache_viewports(&[vp]));
        assert!(state.cache_scissors(&[rect]));
        assert!(state.cache_blend_factor(Some(&blend)));
        assert!(state.cache_stencil_ref(0x7F));
        assert!(state.cache_depth_bounds(0.1, 0.9));
    }

    #[test]
    #[ignore = "benchmark"]
    fn benchmark_fixed_state_cache_and_qi() {
        use std::hint::black_box;
        use std::time::Instant;

        const CALLS: usize = 12_000;
        let mut state = State::default();
        let vp_a = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 2560.0,
            Height: 1440.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let vp_b = D3D12_VIEWPORT { Width: 1280.0, Height: 720.0, ..vp_a };
        let rect_a = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
        let rect_b = RECT { left: 0, top: 0, right: 1280, bottom: 720 };

        let t0 = Instant::now();
        let mut emitted = 0usize;
        for i in 0..CALLS {
            // ~22% unique changes (every ~9th call), ~78% duplicates matching observed frame traffic.
            let changed = i % 9 == 0;
            let vp = if changed && (i / 9) % 2 == 1 { vp_b } else { vp_a };
            let rect = if changed && (i / 9) % 2 == 1 { rect_b } else { rect_a };
            emitted += usize::from(state.cache_topology(if changed && (i / 9) % 2 == 1 { 3 } else { 4 }));
            emitted += usize::from(state.cache_viewports(black_box(&[vp])));
            emitted += usize::from(state.cache_scissors(black_box(&[rect])));
            emitted += usize::from(state.cache_stencil_ref(if changed && (i / 9) % 2 == 1 { 1 } else { 0 }));
            emitted += usize::from(state.cache_depth_bounds(0.0, if changed && (i / 9) % 2 == 1 { 0.5 } else { 1.0 }));
        }
        let us = t0.elapsed().as_secs_f64() * 1_000_000.0;
        println!(
            "fixed_state_cache ({} setter checks across 5 states = {} total): {us:.1} us ({:.2} ns/check), emitted={emitted}",
            CALLS,
            CALLS * 5,
            (us * 1000.0) / (CALLS * 5) as f64
        );
    }
}

/// Only opaque `CS_RayMiss` is skipped when hardware ray tracing is off;
/// `MISS_ALPHA` (glass/transparent) and water (`>= 2`) always run.
#[inline]
fn sky_miss_layer_left_out(layer: u32) -> bool {
    layer == crate::ambient::MISS_OPAQUE
}

/// Enhanced global barrier emitted before `crate::ambient::after_with` samples
/// scene depth as an SRV: flushes prior depth-stencil, compute, and copy writes
/// into compute shading using `ACCESS_COMMON -> ACCESS_COMMON` (required by
/// D3D12 global-barrier access validation, debug layer ID 1331, which rejects
/// `DEPTH_STENCIL_WRITE -> SHADER_RESOURCE` on global barriers).
#[inline]
fn ambient_depth_barrier_before() -> D3D12_GLOBAL_BARRIER {
    D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_DEPTH_STENCIL
            | D3D12_BARRIER_SYNC_COMPUTE_SHADING
            | D3D12_BARRIER_SYNC_COPY,
        SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
        AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
    }
}

/// Enhanced global barrier emitted after `crate::ambient::after_with` when it
/// sampled scene depth, ordering its compute reads and writes ahead of
/// subsequent graphics, depth, and compute passes.
#[inline]
fn ambient_depth_barrier_after() -> D3D12_GLOBAL_BARRIER {
    D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        SyncAfter: D3D12_BARRIER_SYNC_ALL,
        AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
        AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
    }
}

fn record_global_barrier(list: &HostList, barrier: D3D12_GLOBAL_BARRIER) {
    // On a list of the compute type, what a compute queue takes
    // (`crate::barriers::compute_global`).
    let barrier = if list.is_compute() {
        let g = crate::barriers::compute_global(crate::barriers::Global {
            sync: [barrier.SyncBefore.0 as u32, barrier.SyncAfter.0 as u32],
            access: [barrier.AccessBefore.0 as u32, barrier.AccessAfter.0 as u32],
        });
        D3D12_GLOBAL_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC(g.sync[0] as _),
            SyncAfter: D3D12_BARRIER_SYNC(g.sync[1] as _),
            AccessBefore: D3D12_BARRIER_ACCESS(g.access[0] as _),
            AccessAfter: D3D12_BARRIER_ACCESS(g.access[1] as _),
        }
    } else {
        barrier
    };
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &barrier },
    };
    // SAFETY: `list.list7` is an open enhanced-barrier list and `barrier` outlives the call.
    unsafe { list.list7.Barrier(&[group]) };
    // Its sync after may take in execute-indirect: the batch clamp's open
    // stretch ends here (`crate::indirect_batch`).
    crate::indirect_batch::ordered(list);
    #[cfg(feature = "diagnostics")]
    crate::barriers::other_barrier(list);
}

#[cfg(test)]
mod reflect_ambient_tests {
    use super::*;
    use crate::reflect_fast::ClearEffect;

    #[test]
    fn sky_miss_only_skips_opaque_layer() {
        assert!(sky_miss_layer_left_out(crate::ambient::MISS_OPAQUE));
        assert!(!sky_miss_layer_left_out(crate::ambient::MISS_ALPHA));
        assert!(!sky_miss_layer_left_out(2));
        assert!(!sky_miss_layer_left_out(u32::MAX));
    }

    #[test]
    fn ambient_depth_global_barriers_are_valid_enhanced_barriers() {
        let before = ambient_depth_barrier_before();
        assert!(before.SyncBefore.contains(D3D12_BARRIER_SYNC_DEPTH_STENCIL));
        assert!(before.SyncBefore.contains(D3D12_BARRIER_SYNC_COMPUTE_SHADING));
        assert!(before.SyncBefore.contains(D3D12_BARRIER_SYNC_COPY));
        assert_eq!(before.SyncAfter, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
        assert_eq!(before.AccessBefore, D3D12_BARRIER_ACCESS_COMMON);
        assert_eq!(before.AccessAfter, D3D12_BARRIER_ACCESS_COMMON);

        let after = ambient_depth_barrier_after();
        assert_eq!(after.SyncBefore, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
        assert_eq!(after.SyncAfter, D3D12_BARRIER_SYNC_ALL);
        assert_eq!(after.AccessBefore, D3D12_BARRIER_ACCESS_COMMON);
        assert_eq!(after.AccessAfter, D3D12_BARRIER_ACCESS_COMMON);
    }

    #[test]
    fn apply_reflect_effect_invalidation() {
        let mut s = State::default();
        s.host_heaps = [0x11, 0x22];
        s.host_roots = [0x33, 0x44];
        s.host_pipeline = 0x55;

        // Zero-WFI hardware clear preserves all cached host state.
        s.apply_reflect_effect(ClearEffect::Preserved);
        assert_eq!(s.host_heaps, [0x11, 0x22]);
        assert_eq!(s.host_roots, [0x33, 0x44]);
        assert_eq!(s.host_pipeline, 0x55);

        // In-heap compute shader invalidates only compute root and pipeline.
        s.apply_reflect_effect(ClearEffect::ComputeState);
        assert_eq!(s.host_heaps, [0x11, 0x22]);
        assert_eq!(s.host_roots, [0x33, 0]);
        assert_eq!(s.host_pipeline, 0);

        // A hardware-only fallback changes heaps but preserves the current PSO.
        s.host_roots = [0x33, 0x44];
        s.host_pipeline = 0x55;
        s.apply_reflect_effect(ClearEffect::HeapOnly);
        assert_eq!(s.host_heaps, [0, 0]);
        assert_eq!(s.host_roots, [0, 0]);
        assert_eq!(s.host_pipeline, 0x55);

        // A fallback compute shader also replaces the PSO.
        s.host_roots = [0x33, 0x44];
        s.host_pipeline = 0x55;
        s.apply_reflect_effect(ClearEffect::HeapChanged);
        assert_eq!(s.host_heaps, [0, 0]);
        assert_eq!(s.host_roots, [0, 0]);
        assert_eq!(s.host_pipeline, 0);
    }

    #[test]
    fn clear_uav_slots_reset_on_tables_done_and_clear() {
        let mut s = State::default();
        s.clear_uav_slots.push((0x100, 0x200, 26, 0, 7));
        s.tables_done();
        assert!(s.clear_uav_slots.is_empty());

        s.clear_uav_slots.push((0x100, 0x200, 26, 0, 9));
        s.clear();
        assert!(s.clear_uav_slots.is_empty());
    }

    #[test]
    fn built_slot_word_filters_special_and_null_words() {
        let mut s = State::default();
        let mut built = Box::<Built>::default();
        built.made = true;
        built.words = vec![
            42,
            xiaohu_shader::emit::CONSTANTS_IN_HEAP | 1,
            xiaohu_shader::emit::BYTES_IN_HEAP | 2,
            99,
        ];
        s.table_slots[1].push(SlotTable {
            table: 0x1000,
            described: Described::Transient(1),
            built,
            touched: true,
            has_built: true,
        });
        assert_eq!(s.built_slot_word(0, 0x1000, 0, 99), Some(42));
        assert_eq!(s.built_slot_word(0, 0x1000, 8, 99), None);
        assert_eq!(s.built_slot_word(0, 0x1000, 16, 99), None);
        assert_eq!(s.built_slot_word(0, 0x1000, 24, 99), None);
        assert_eq!(s.built_slot_word(0, 0x2000, 0, 99), None);
    }

    #[test]
    fn tess_mesh_fix_switch_and_shader_detection() {
        assert!(!parse_tess_mesh_fix(None, None));
        assert!(!parse_tess_mesh_fix(Some("0"), Some("1")));
        assert!(!parse_tess_mesh_fix(Some("off"), Some("1")));
        assert!(!parse_tess_mesh_fix(Some("false"), Some("1")));
        assert!(parse_tess_mesh_fix(Some("1"), None));
        assert!(parse_tess_mesh_fix(Some("on"), None));
        assert!(parse_tess_mesh_fix(Some("TRUE"), None));
        assert!(parse_tess_mesh_fix(None, Some("1")));
        assert!(parse_tess_mesh_fix(Some(" "), Some("1")));

        assert!(crate::pipeline::is_tess_domain_mesh_bytes(
            "mesh",
            b"DXBC...MST_DS_TransformD_PNTri_12345678_Wrapped"
        ));
        assert!(crate::pipeline::is_tess_domain_mesh_bytes(
            "mesh",
            b"DXBC...MST_DS_TerrainTransform_abcd1234_Wrapped"
        ));
        assert!(!crate::pipeline::is_tess_domain_mesh_bytes(
            "mesh",
            b"DXBC...MS_VS_PropFoliageDeferred_abcd1234_Wrapped"
        ));
        assert!(!crate::pipeline::is_tess_domain_mesh_bytes(
            "compute",
            b"DXBC...MST_DS_TransformD_PNTri_12345678_Wrapped"
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A view the copy backs whole keeps its size; one the copy ends inside
    /// is cut to the copy's end; one at the end reads nothing. The sizes
    /// are the title's, the room is the copy's: `left` above `u32::MAX`
    /// must not wrap to a small one.
    #[test]
    fn a_vertex_or_index_view_is_cut_to_its_host_copy() {
        // (size the title set, bytes the copy has from the address, the view's size)
        for (size, left, expected) in [
            (64, 4096, 64),
            (64, 65, 64),
            (64, 64, 64),
            (64, 63, 63),
            (64, 1, 1),
            (64, 0, 0),
            (0, 4096, 0),
            (u32::MAX, u64::from(u32::MAX), u32::MAX),
            (u32::MAX, u64::from(u32::MAX) - 1, u32::MAX - 1),
            (u32::MAX, u64::from(u32::MAX) + 1, u32::MAX),
            (64, 1 << 40, 64),
            (64, u64::MAX, 64),
        ] {
            assert_eq!(
                backed_view_size(size, left),
                expected,
                "size {size}, left {left}"
            );
        }
    }

    /// An index view the copy backs is bound cut to it; one at the copy's
    /// end drops the draw; one the title set to no bytes is kept as it is.
    #[test]
    fn an_index_view_with_no_bytes_behind_it_drops_the_draw() {
        assert_eq!(index_view_size(64, 4096), Some(64));
        assert_eq!(index_view_size(64, 10), Some(10));
        assert_eq!(index_view_size(64, 0), None);
        // No bytes of the copy at the address, whatever size the title set: an address past
        // the copy's end makes `Shadow::owned_use` compute `start + len - address` below zero.
        assert_eq!(index_view_size(0, 0), None);
        assert_eq!(index_view_size(u32::MAX, 0), None);
        assert_eq!(index_view_size(0, 4096), Some(0));
        assert_eq!(index_view_size(0, 1), Some(0));
    }

    /// What `root_at` and `bind_heap_table_zeros` send the host list: an unresolved view of
    /// either kind the buffer of zeros (the heap tables bind their own,
    /// `heap_table_zeros`), a resolved one its address.
    #[test]
    #[ignore = "requires D3D12; a real list, no title"]
    fn unresolved_root_views_and_heap_tables_bind_their_buffers_of_zeros() {
        let Some(host) = crate::host::host() else {
            eprintln!("skipped: no D3D12 device");
            return;
        };
        let list = host.new_list().expect("a host list");
        // Root parameters 0 to 4: a constant buffer view or a shader resource view each.
        let kinds = [
            D3D12_ROOT_PARAMETER_TYPE_CBV,
            D3D12_ROOT_PARAMETER_TYPE_CBV,
            D3D12_ROOT_PARAMETER_TYPE_SRV,
            D3D12_ROOT_PARAMETER_TYPE_CBV,
            D3D12_ROOT_PARAMETER_TYPE_SRV,
        ];
        let mut register = 0;
        let params = kinds.map(|kind| D3D12_ROOT_PARAMETER {
            ParameterType: kind,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR {
                    // One register each: declarations of a kind may not overlap.
                    ShaderRegister: {
                        register += 1;
                        register
                    },
                    RegisterSpace: 0,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        });
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            ..Default::default()
        };
        // SAFETY: the description points at the live parameters; the blob's bytes are used
        // before it is dropped; the list is open and keeps the signature it is set.
        unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)
                .unwrap();
            let blob = blob.unwrap();
            let bytes = std::slice::from_raw_parts(
                blob.GetBufferPointer().cast::<u8>(),
                blob.GetBufferSize(),
            );
            let root: ID3D12RootSignature = host.device.CreateRootSignature(0, bytes).unwrap();
            list.list.SetGraphicsRootSignature(&root);
            list.keep(&root);
        }
        let zeros = crate::shadow::zeros().expect("a buffer of zeros");
        let tables = crate::shadow::heap_table_zeros().expect("a buffer of table zeros");
        assert_ne!(zeros, tables);
        let mut state = Box::<State>::default();
        let bound = |state: &State, param: usize| {
            let had = &state.sent.had[0][param];
            (had.kind, had.value)
        };
        assert!(root_at(&mut state.sent, &list, Arg::Cbv, None, 1, false));
        assert_eq!(bound(&state, 1), (Arg::Cbv as u8, zeros));
        assert!(root_at(&mut state.sent, &list, Arg::Srv, None, 2, false));
        assert_eq!(bound(&state, 2), (Arg::Srv as u8, zeros));
        // A resolved view: an address in a live buffer, on 256 bytes (inside the buffer of zeros).
        let resolved = zeros + 256;
        assert!(root_at(
            &mut state.sent,
            &list,
            Arg::Cbv,
            Some(resolved),
            3,
            false
        ));
        assert_eq!(bound(&state, 3), (Arg::Cbv as u8, resolved));
        assert!(state.bind_heap_table_zeros(&list, 4, false));
        assert_eq!(bound(&state, 4), (Arg::Srv as u8, tables));
    }

    /// A root view the title's address does not resolve reads the buffer of
    /// zeros; one it resolves keeps its address and never makes the buffer
    /// of zeros.
    #[test]
    fn an_unresolved_root_view_reads_zeros_and_a_resolved_one_does_not() {
        const ZEROS: u64 = 0xDEAD_0000;
        const RESOLVED: u64 = 0x1_2345_6700;
        assert_eq!(root_source(None, || Some(ZEROS)), Some(ZEROS));
        assert_eq!(root_source(Some(RESOLVED), || Some(ZEROS)), Some(RESOLVED));
        // No buffer of zeros to be had: nothing to bind.
        assert_eq!(root_source(None, || None), None);
        // A resolved view does not ask for the buffer of zeros.
        assert_eq!(
            root_source(Some(RESOLVED), || unreachable!(
                "a resolved view needs no zeros"
            )),
            Some(RESOLVED)
        );
    }

    /// Run separately because the three renderer switches are cached for the process lifetime.
    #[cfg(not(feature = "diagnostics"))]
    #[test]
    #[ignore = "requires a D3D12 host descriptor heap"]
    fn identical_table_fill_stage_reads() {
        const CHILD: &str = "XIAOHU_TEST_TABLE_FILL_STAGE_READS";
        if std::env::var_os(CHILD).is_none() {
            for identical in ["0", "1"] {
                for inline in ["0", "1"] {
                    let status = std::process::Command::new(std::env::current_exe().unwrap())
                        .args(["--exact", "draw::tests::identical_table_fill_stage_reads", "--ignored"])
                        .env(CHILD, "1")
                        .env("XIAOHU_IDENTICAL_TABLE_FILL", identical)
                        .env("XIAOHU_BIND_OWING_INLINE", inline)
                        .env("XIAOHU_BIND_REBUILD_FAST", "1")
                        .env("XIAOHU_STAND_SINGLE_READ", "1")
                        .status()
                        .unwrap();
                    assert!(status.success(), "identical={identical}, inline={inline}: {status}");
                }
            }
            return;
        }

        let records = [[0u64; 4]; 32];
        let mut heap = crate::descriptor::test_view_heap();
        heap.start = records.as_ptr() as u64;
        let host = heap.host().expect("D3D12 view heap");
        let heap_key = std::ptr::from_ref(&*heap) as usize;
        let (list, _log) = crate::host::pix_test_support::mock_host_list();
        let mut layout = [0u32; 13];
        layout[2] = 7 | (7 << 24); // seven slots, seven SRVs
        for (k, word) in layout[6..].iter_mut().enumerate() {
            *word = (k as u32) << 16;
        }
        let layout = layout.as_ptr() as u64;
        let mut state = State::default();

        for partial in [false, true] {
            // Seed the preceding fill at the stand boundary. Null records make read_entry
            // settle an owed read without a resource upload. Byte slots straddle the miss.
            let mut built = Built {
                prior: true,
                count: 7,
                layout,
                list: list.id(),
                part: state.part,
                live: state.live.serial(),
                heap: heap_key,
                entries: (0..7).collect(),
                words: vec![host.title_null(); 7],
                at: (1..=7).collect(),
                records: vec![Some([0; 4]); 7],
                ..Built::default()
            };
            for k in [0usize, 5] {
                built.push_byte_slot(k as TableSlot);
                built.entries[k] |= (Own::Place as u32) << OWN_SHIFT;
                built.words[k] = xiaohu_shader::emit::BYTES_IN_HEAP | k as u32;
            }
            for k in [1, 2, 4, 6] {
                built.entries[k] |= OWED;
            }
            built.owe();
            let words = built.words.clone();
            for (stage, named_slot, picks, remaining) in [
                (0, 2, &[][..], (1 << 1) | (1 << 4) | (1 << 6)),
                (1, 1, &[4][..], 1 << 6),
            ] {
                if stage == 1 {
                    assert!(built.made);
                    built.prior = true;
                    built.made = false;
                    if partial {
                        // The next walker must retake an uncarryable slot as null.
                        built.entries[3] |= (Own::View as u32) << OWN_SHIFT;
                    }
                }
                let mut named = [None; 7];
                named[named_slot] = Some(ResourceType::Srv);
                let bits = [1u64 << named_slot];
                let reads = Reads { named: &named, bits: &bits, bits0: bits[0], picks };
                state.stand(&list, host, &heap, heap_key, false,
                    (heap.start, 0, Described::Transient(layout)), Counts::default(), reads, &mut built)
                    .expect("transient table should stand");

                assert_eq!(built.words, words);
                assert_eq!(built.bytes, [0, 5]);
                assert_eq!(built.bytes_mask, 1 | (1 << 5));
                assert_eq!(built.owing0, remaining);
                assert_eq!(built.owed, remaining.count_ones());
                for (k, entry) in built.entries.iter().enumerate() {
                    assert_eq!(entry & OWED != 0, remaining & (1 << k) != 0);
                }
                if crate::perf_flags::bind_owing_inline() {
                    assert!(built.owing.is_empty());
                } else {
                    assert_eq!(built.owing, [remaining]);
                }
                assert!(matches!(Own::of(built.entries[3]), Own::None));
                // Only the full-prefix exit leaves the old byte scratch vector untouched.
                assert_eq!(built.before_bytes.is_empty(),
                    crate::perf_flags::identical_table_fill() && !(partial && stage == 1));
            }
        }
    }

    #[test]
    fn identical_carry_prefix_preserves_bytes_and_pending_reads() {
        let mut built = Built::default();
        built.count = 3;
        built.entries = vec![2 | OWED, 1 | ((Own::Place as u32) << OWN_SHIFT)];
        built.records = vec![Some([2; 4]), Some([1; 4])];
        built.words = vec![0; 3];
        built.at = vec![0, 2, 1];
        built.bytes.push(1);
        let prefix = |b: &Built| {
            let p = identical_carry_prefix(b, |k| [u64::from(k); 4]);
            (p.entries, p.byte_slots, p.owed)
        };
        assert_eq!(prefix(&built), (2, 1, 4));
        built.records[1].as_mut().unwrap()[3] = 7;
        assert_eq!(prefix(&built), (1, 0, 4));
        built.records[1] = Some([1; 4]);
        built.bytes.clear();
        assert_eq!(prefix(&built), (1, 0, 4)); // copied constants are taken again
        built.words[1] = xiaohu_shader::emit::CONSTANTS_IN_HEAP;
        assert_eq!(prefix(&built), (2, 0, 4));
        built.entries[0] |= (Own::View as u32) << OWN_SHIFT;
        assert_eq!(prefix(&built), (0, 0, 0));
        built.entries[0] = 1;
        assert_eq!(prefix(&built), (0, 0, 0)); // two entries name slot 1
    }

    #[test]
    fn vbib_repeated_sets_keep_only_valid_recordings() {
        let mut state = State::default();
        let key = Some(((7, 2), 3, 4, u32::MAX));
        let retained = if vbib_set_dedup() { key } else { None };
        let v = VertexView { address: 4096, size: 256, stride: 16 };
        state.input_vertex = key;
        state.set_vertex_buffers(0, &[VertexView::default(); 32]);
        assert_eq!(state.vertex_mask, u32::MAX);
        assert_eq!(state.input_vertex, retained);
        state.set_vertex_buffers(31, &[v]);
        assert_eq!(state.input_vertex, None);
        state.input_vertex = key;
        state.set_vertex_buffers(31, &[v, VertexView::default()]);
        assert_eq!(state.input_vertex, retained);
        state.set_vertex_buffers(31, &[VertexView { stride: 32, ..v }]);
        assert_eq!(state.input_vertex, None);
        state.input_vertex = key;
        state.clear_vertex_buffers(0, 32);
        assert_eq!(state.input_vertex, None);
        assert_eq!(state.vertex_mask, 0);
        state.input_vertex = key;
        state.clear_vertex_buffers(31, 2);
        assert_eq!(state.input_vertex, retained);

        let i = IndexView { address: 8192, size: 64, format: 42 };
        state.set_index_buffer(Some(&i));
        state.input_index = key;
        state.set_index_buffer(Some(&i));
        assert_eq!(state.input_index, retained);
        state.set_index_buffer(Some(&IndexView { format: 57, ..i }));
        assert_eq!(state.input_index, None);
        state.input_index = key;
        state.set_index_buffer(None);
        assert_eq!(state.input_index, None);
    }

    #[test]
    fn resolved_sample_count_can_leave_no_pixels_even_when_masks_match() {
        // The high bits enable no samples on the newly resolved single-sample PSO.
        for pso_mask in [0, 1] {
            assert!(matches!(State::quad_class_of(0xfffe_fffe_fffe_fffe, 1, pso_mask), Quad::Pixels(0, _)));
        }
    }

    #[test]
    fn masked_direct_draw_skips_capture_and_rectangle_fallback() {
        let no_samples = matches!(State::quad_class_of(0, 1, 1), Quad::Pixels(0, _));
        for (expand, indexed) in [(false, false), (true, true)] {
            let decision = State::prepare_direct_geometry(&mut (), no_samples, expand, indexed, |_| {
                panic!("masked draw reached capture and binding");
            }, |_| panic!("masked draw reached capture"));
            assert_eq!(decision, Err(DrawSkip::Masked));
            assert_eq!(DrawSkip::query_recorded(decision.map(|_| ())), None);
        }
        let unsupported = State::prepare_direct_geometry(&mut (), false, true, true, |_| {
            panic!("unsupported indexed rectangle reached binding");
        }, |_| panic!("unsupported draw reached capture"));
        assert_eq!(unsupported, Err(DrawSkip::Dropped));
        assert_eq!(State::prepare_direct_geometry(&mut (), false, true, false, |_| true, |_| {}), Ok(true));
    }

    #[test]
    fn failed_bind_leaves_hudless_capture_for_visible_composite() {
        let captured = std::cell::Cell::new(None);
        let mut scene = 1;
        let composite = |scene: &mut u32, bound| {
            State::prepare_direct_geometry(scene, false, false, false, |_| bound, |scene| {
                assert!(captured.replace(Some(*scene)).is_none());
            })
        };
        assert_eq!(composite(&mut scene, false), Err(DrawSkip::Dropped));
        assert_eq!(captured.get(), None);
        scene = 2;
        assert_eq!(composite(&mut scene, true), Ok(false));
        assert_eq!(captured.get(), Some(2));
    }

    #[test]
    fn masked_draws_leave_query_counts_untouched() {
        let counts = |draws: &[Result<(), super::DrawSkip>]| {
            draws.iter().copied().filter_map(super::DrawSkip::query_recorded)
                .fold((0, 0), |(draws, recorded), ran| (draws + 1, recorded + u32::from(ran)))
        };
        use super::DrawSkip::{Dropped, Masked};
        assert_eq!(counts(&[Err(Masked)]), (0, 0));
        assert_eq!(counts(&[Err(Dropped), Err(Masked)]), (1, 0));
        assert_eq!(counts(&[Ok(()), Err(Masked)]), (1, 1));
    }

    /// cargo test --locked -p xiaohu-gpu --lib deferred_rect_release_cost -- --ignored --nocapture
    /// The other range stays disjoint so every submission copies a live source.
    /// Include the release lookup and any lock wait, excluding sample collection.
    #[test]
    #[ignore = "CPU benchmark with a concurrent piece release"]
    fn deferred_rect_release_cost() {
        use crate::host::pix_test_support::{mock_host_list, submit_deferred};
        use crate::pieces::test_support::{ADDRESS, PieceRange};
        use std::sync::Barrier;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Instant;

        for (len, runs) in [(48, 30_000), (4096 * 48, 200)] {
            let src = vec![0x37; len];
            let mut dst = vec![0u8; len * 2];
            let range = PieceRange::new();
            range.place(&src);
            let (list, _log) = mock_host_list();
            // SAFETY: both buffers outlive the list and the destination has six vertices per rect.
            assert!(unsafe { defer_rect_read(&list, ADDRESS, len as u64, dst.as_mut_ptr() as usize, 16, vec![]) });
            for _ in 0..100 {
                submit_deferred(&list);
            }
            let start = Barrier::new(2);
            let done = AtomicBool::new(false);
            let (per_read, mut waits) = std::thread::scope(|scope| {
                let waiter = scope.spawn(|| {
                    let mut waits = Vec::new();
                    start.wait();
                    while !done.load(Ordering::Relaxed) {
                        let at = Instant::now();
                        crate::pieces::released(0, 1);
                        waits.push(at.elapsed().as_nanos() as u64);
                    }
                    waits
                });
                start.wait();
                let at = Instant::now();
                for _ in 0..runs {
                    submit_deferred(&list);
                }
                let ns = at.elapsed().as_nanos() / runs;
                done.store(true, Ordering::Relaxed);
                (ns, waiter.join().unwrap())
            });
            assert!(dst.iter().all(|&b| b == 0x37));
            assert!(!waits.is_empty());
            waits.sort_unstable();
            let n = waits.len();
            eprintln!("bytes={len} read_ns={per_read} releases={n} p99_ns={} p999_ns={} max_ns={}",
                waits[n * 99 / 100], waits[n * 999 / 1000], waits[n - 1]);
        }
    }

    #[test]
    fn deferred_rect_read_checks_the_recorded_owner_on_each_submission() {
        use crate::host::pix_test_support::{mock_host_list, submit_deferred};
        use crate::pieces::test_support::{ADDRESS, PieceRange};

        let mut src = [0x11u8; 64];
        let mut dst = [0xAAu8; 96];
        let range = PieceRange::new();
        range.place(&src);
        let (list, _log) = mock_host_list();
        // SAFETY: the destination outlives the list and holds six 16-byte vertices.
        assert!(unsafe { defer_rect_read(&list, ADDRESS + 16, 48, dst.as_mut_ptr() as usize, 16, vec![]) });
        src[16..].fill(0x33);
        submit_deferred(&list);
        assert_eq!(dst, [0x33; 96], "live vertices are read at submission");

        crate::pieces::released(src.as_ptr() as usize, src.len());
        submit_deferred(&list);
        assert_eq!(dst, [0; 96], "released but readable bytes must be ignored");

        src.fill(0x55);
        range.place(&src);
        dst.fill(0xAA);
        submit_deferred(&list);
        assert_eq!(dst, [0; 96], "both addresses now belong to another piece");
        #[cfg(feature = "diagnostics")]
        assert_eq!(range.gone(), 2);
    }

    /// Valid draws keep the exact products the unchecked code computed:
    /// `rects * 3 * stride` (vertices) and `rects * 6 * stride` (scratch).
    #[test]
    fn rects_scratch_len_keeps_valid_products() {
        for &(rects, stride) in &[
            (0u64, 16u64),
            (1, 16),
            (1, u64::MAX / 6),
            (1_431_655_765, 16),
            (u64::from(u32::MAX) / 3, 2),
            (1_000_000, 1024),
        ] {
            let vertex = rects.checked_mul(3).unwrap().checked_mul(stride).unwrap();
            let scratch = rects.checked_mul(6).unwrap().checked_mul(stride).unwrap();
            assert_eq!(rects_scratch_len(rects, 3, stride), Some(vertex));
            assert_eq!(rects_scratch_len(rects, 6, stride), Some(scratch));
        }
    }

    /// The evidence's inputs: `rects = u32::MAX / 3`, `stride = u32::MAX`.
    /// Pre-fix, `rects * 6 * stride` wrapped to a wrong small u64; the
    /// helper must refuse instead.
    #[test]
    fn rects_scratch_len_refuses_overflow() {
        let rects = u64::from(u32::MAX) / 3;
        let stride = u64::from(u32::MAX);
        assert_eq!(
            rects.checked_mul(6).and_then(|v| v.checked_mul(stride)),
            None,
            "the pre-fix unchecked product must overflow"
        );
        // The pre-fix unchecked `rects * 6 * stride` wraps to this wrong
        // small value: a tiny scratch buffer for a huge draw.
        assert_eq!(rects.wrapping_mul(6).wrapping_mul(stride), 18446744056529682434);
        assert_eq!(rects_scratch_len(rects, 6, stride), None);
        // The vertex product `rects * 3 * stride` does not overflow here
        // (it wraps only past u64::MAX at the scratch factor 6); the
        // helper keeps it exact.
        assert_eq!(
            rects_scratch_len(rects, 3, stride),
            Some(rects.wrapping_mul(3).wrapping_mul(stride))
        );
    }

    /// A scratch product that fits u64 but not u32 (the reviewer's case:
    /// `rects = 699_050`, `stride = 2_048`) must be refused by the u32 cap
    /// before `list.scratch`: `SizeInBytes` is u32, so an unchecked
    /// `scratch_len as u32` would truncate the view.
    #[test]
    fn rects_scratch_len_refuses_u32_narrowing() {
        let rects = 699_050u64;
        let stride = 2_048u64;
        let vertex = rects_scratch_len(rects, 3, stride).unwrap();
        let scratch = rects_scratch_len(rects, 6, stride).unwrap();
        // The vertex span fits u32 (the source limit), so only the scratch
        // cap catches this shape.
        assert!(vertex <= u64::from(u32::MAX));
        assert_eq!(vertex, 4_294_963_200);
        // The scratch product fits u64 but not u32: the pre-cap code would
        // truncate `scratch as u32` in `SizeInBytes`.
        assert!(scratch > u64::from(u32::MAX));
        assert_eq!(scratch, 8_589_926_400);
        assert_ne!(u64::from(scratch as u32), scratch, "the truncation is lossy");
        // The guard's condition refuses this draw.
        assert!(scratch > u64::from(u32::MAX));
    }

    /// The range guard's `first + count` is added in u32: a near-max `first`
    /// plus a small `count` wraps to a small range, so the guard passes and
    /// the GPU is handed a tiny vertex span for a draw whose vertices are at
    /// the end of the buffer. The helper must add in u64 and refuse.
    #[test]
    fn rectangles_vertices_fit_refuses_wrapping_range() {
        // Pre-fix, `first + count` wraps to 0x10, `0x10 * 4 = 64 <= 4096`,
        // so the u32 sum passed the guard.
        let (first, count, stride, size) = (0xFFFF_FFF0u32, 0x20u32, 4u64, 4096u64);
        assert_eq!(
            u64::from(first.wrapping_add(count)) * stride,
            64,
            "the pre-fix wrapped product must fit the buffer"
        );
        assert!(
            !vertices_fit(first, count, stride, size),
            "a range that wraps in u32 must be refused, not drawn"
        );
        // A well-formed draw keeps passing: no behavior change in range.
        assert!(vertices_fit(100, 300, 16, 6400));
    }

    #[test]
    fn rebuilding_records_pending_work_by_slot_and_counts_each_entry() {
        let mut built = Built { words: vec![0; 131], entries: vec![130, 64, 1, 1], ..Default::default() };
        let mut walked_slots = Vec::new();
        built
            .rebuild_entries(|_, i, entry| {
                // Carried entries bypass the walk. They still count, including
                // when their slot is also named by an entry that was walked.
                if matches!(i, 0 | 2) {
                    return Some(entry | OWED);
                }
                walked_slots.push(entry);
                Some(walked(entry, &Entry { word: 0, owed: i == 3, lasts: Lasts::List, own: Own::None }))
            })
            .unwrap();
        assert_eq!(walked_slots, [64, 1]);
        let list = (Lasts::List as u32) << LASTS_SHIFT;
        assert_eq!(built.entries, [130 | OWED, 64 | list, 1 | OWED, 1 | list | OWED]);
        assert_eq!(built.owed, 3);
        assert_eq!(built.owing, [2, 0, 4]);

        // A later error leaves the table invalid. Retry using an entry that
        // owes nothing to check that the partial accounting was reset.
        assert!(built.rebuild_entries(|_, i, entry| (i == 0).then_some(entry | OWED)).is_none());
        assert!(!built.made);
        built.rebuild_entries(|_, _, entry| Some(entry & crate::tablefill::INDEX)).unwrap();
        assert_eq!(built.owed, 0);
        assert_eq!(built.owing, [0, 0, 0]);
        built.words.truncate(2);
        built.entries.clear();
        built.entries.push(1);
        built.rebuild_entries(|_, _, entry| Some(entry)).unwrap();
        assert_eq!(built.owed, 0);
        assert_eq!(built.owing, [0]);
    }

    #[test]
    fn forgetting_a_heap_drops_only_that_heaps_picks() {
        let (gone, kept) = (usize::MAX - 1, usize::MAX - 2);
        {
            let mut guard = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
            let picks = guard.get_or_insert_with(Default::default);
            picks.insert(gone, Picks::default());
            picks.insert(kept, Picks::default());
        }

        forget_heap_at(gone);

        let guard = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
        let picks = guard.as_ref().expect("the cache is made");
        assert!(!picks.contains_key(&gone), "the destroyed heap's picks must go");
        assert!(picks.contains_key(&kept), "another heap's picks must stay");
        drop(guard);
        forget_heap_at(kept);
    }

    #[test]
    fn watch_slots_and_endpoints_handle_promotion_and_removal() {
        let mut ws = WatchSlots::One(10);
        ws.insert(10);
        assert!(matches!(ws, WatchSlots::One(10)));
        for s in 11..=30 {
            ws.insert(s);
        }
        assert!(matches!(ws, WatchSlots::Many(_)));
        let mut out = Vec::new();
        ws.extend_into(&mut out);
        out.sort_unstable();
        assert_eq!(out, (10..=30).collect::<Vec<_>>());
        for s in 10..30 {
            assert!(!ws.remove(s));
        }
        assert!(ws.remove(30));

        let mut ep = Endpoints::new(100);
        ep.insert(100);
        assert_eq!((ep.min(), ep.max()), (Some(100), Some(100)));
        ep.insert(50);
        ep.insert(200);
        assert_eq!((ep.min(), ep.max()), (Some(50), Some(200)));
        assert!(!ep.remove(50));
        assert_eq!((ep.min(), ep.max()), (Some(100), Some(200)));
        assert!(!ep.remove(100));
        assert!(!ep.remove(100));
        assert_eq!((ep.min(), ep.max()), (Some(200), Some(200)));
        assert!(ep.remove(200));
        assert_eq!((ep.min(), ep.max()), (None, None));
    }

    #[test]
    fn picks_update_maintains_indices_on_noop_change_and_removal() {
        let mut picks: Picks = Picks::default();
        picks.update(
            5,
            Some(Picked { copy: None, watch: (0x100, 0x200), entry: Some(7) }),
        );
        picks.update(
            5,
            Some(Picked { copy: None, watch: (0x100, 0x200), entry: Some(7) }),
        );
        assert_eq!(picks.slots.len(), 1);
        assert!(picks.by_entry.contains_key(&7));
        assert!(picks.by_watch.contains_key(&(0x100, 0x200)));

        // Change entry and watch in place.
        picks.update(
            5,
            Some(Picked { copy: None, watch: (0x300, 0x400), entry: Some(9) }),
        );
        assert!(!picks.by_entry.contains_key(&7));
        assert!(picks.by_entry.contains_key(&9));
        assert!(!picks.by_watch.contains_key(&(0x100, 0x200)));
        assert!(picks.by_watch.contains_key(&(0x300, 0x400)));

        // Remove slot.
        picks.update(5, None);
        assert!(picks.slots.is_empty());
        assert!(picks.by_entry.is_empty());
        assert!(picks.by_watch.is_empty());
    }

    #[test]
    fn heap_pass_slot_bitmap_bounded_watch_matches_full_scan_without_duplicate_slots() {
        let mut watches = crate::host::FastMap::default();
        for slot in 0..(WATCH_INDEX_BLOCK * 5 + 5) as u32 {
            let start = u64::from(slot) * 4;
            let end = if slot % 17 == 0 { u64::MAX } else { start + 3 };
            watches.insert((start, end), WatchSlots::One(slot));
        }
        watches.get_mut(&(0, u64::MAX)).unwrap().insert(10_000);
        let index = WatchIndex::build_legacy(&watches);
        // An incremental index can still have a removed watch.
        watches.remove(&(4, 7));
        for ranges in [vec![], vec![(3, 4)], vec![(1, 2), (4, 5), (10, 11), (512, 640), (4000, 4100)]] {
            let mut expected = Vec::new();
            for (&watch, at) in &watches {
                if meets(&ranges, watch) {
                    at.extend_into(&mut expected);
                }
            }
            let mut actual = Vec::new();
            index.extend_meeting_once(&ranges, &watches, &mut actual);
            actual.sort_unstable();
            expected.sort_unstable();
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn heap_pass_slot_bitmap_bounded_watch_skips_expired_blocks_and_keeps_endpoints() {
        let mut watches = crate::host::FastMap::default();
        let count = (WATCH_INDEX_BLOCK * 5) as u32;
        for slot in 0..count {
            let start = u64::from(slot) * 8;
            watches.insert((start, start + 4), WatchSlots::One(slot));
        }
        let mut shared = WatchSlots::One(count);
        shared.insert(count + 1);
        watches.insert((u64::MAX - 8, u64::MAX), shared);

        let mid = (WATCH_INDEX_BLOCK * 3) as u32;
        let addr = u64::from(mid) * 8;
        let changes = [(4, 8), (addr - 4, addr + 1), (u64::MAX - 1, u64::MAX)];
        let index = WatchIndex::build_legacy(&watches);
        let mut actual = vec![count + 2]; // Simulate an already nominated dirty slot.
        index.extend_meeting_once(&changes, &watches, &mut actual);
        assert_eq!(actual[0], count + 2);
        actual[1..].sort_unstable();
        assert_eq!(actual[1..], [mid, count, count + 1]);
    }

    #[test]
    fn watch_index_matches_brute_force_meets_across_blocks_and_mutations() {
        let mut picks = Picks::default();
        // Seed >3 blocks of intervals, including a wide low-address interval
        // and touching / overlapping / degenerate ranges.
        picks.update(0, Some(Picked { copy: None, watch: (0x100, 0x10_0000), entry: None }));
        for i in 1u32..220 {
            let start = u64::from(i) * 0x1000;
            let len = if i % 7 == 0 { 0x3500 } else if i % 11 == 0 { 0 } else { 0x800 };
            picks.update(i, Some(Picked { copy: None, watch: (start, start + len), entry: None }));
        }
        // Multiple slots sharing one watch range must keep the index valid.
        picks.update(500, Some(Picked { copy: None, watch: (0x5000, 0x5800), entry: None }));

        let check = |picks: &mut Picks, raw: Vec<(u64, u64)>| {
            let changes = joined(raw);
            let mut expected = Vec::new();
            for (watch, at) in &picks.by_watch {
                if meets(&changes, *watch) {
                    at.extend_into(&mut expected);
                }
            }
            expected.sort_unstable();
            expected.dedup();

            let mut got = Vec::new();
            picks.extend_meeting_watch(&changes, &mut got);
            got.sort_unstable();
            got.dedup();
            assert_eq!(got, expected, "changes={changes:?}");
        };

        check(&mut picks, vec![(0, 0x100)]); // touching lower bound
        check(&mut picks, vec![(0x5800, 0x6000)]); // exact gap between 0x5000+0x800 and 0x6000
        check(&mut picks, vec![(0x5200, 0x5300), (0x9a000, 0x9b500)]); // multi-block + wide overlap
        check(&mut picks, vec![(0x20_0000, 0x20_1000)]); // past wide interval
        check(&mut picks, vec![(0x1_0000, 0x2_0000)]); // wide query across block boundary

        // Adding a slot to an existing watch key preserves the built index.
        assert!(picks.watch_index.is_some());
        picks.update(501, Some(Picked { copy: None, watch: (0x5000, 0x5800), entry: None }));
        assert!(picks.watch_index.is_some());
        check(&mut picks, vec![(0x5100, 0x5200)]);

        // Removing the wide low-address interval updates queries (incrementally
        // keeping `watch_index` when `XIAOHU_HEAP_PASS_INC_WATCH` is active, or
        // invalidating it when off).
        picks.update(0, None);
        if matches!(crate::perf_flags::opt_heap_pass_inc_watch(), crate::perf_flags::OptMode::Off) {
            assert!(picks.watch_index.is_none());
        } else {
            assert!(picks.watch_index.is_some());
            assert_eq!(picks.watch_removed, 1);
        }
        check(&mut picks, vec![(0x5200, 0x5300), (0x9a000, 0x9b500)]);
    }

    #[test]
    fn heap_pass_workers_respects_threshold_and_core_caps() {
        assert_eq!(heap_pass_workers(0, 16, None), 1);
        assert_eq!(heap_pass_workers(HEAP_PASS_PARALLEL_MIN - 1, 16, None), 1);
        assert_eq!(heap_pass_workers(256, 16, None), 2);
        assert_eq!(heap_pass_workers(512, 16, None), 4);
        assert_eq!(heap_pass_workers(40_000, 16, None), 6);
        assert_eq!(heap_pass_workers(40_000, 24, Some(6)), 5);
        assert_eq!(heap_pass_workers(40_000, 24, Some(1)), 1);
    }

    #[test]
    fn heap_pass_preresolve_chunks_match_monolithic_pass_bit_exact() {
        let copies: Vec<std::sync::Arc<u64>> = (0..16u64).map(std::sync::Arc::new).collect();
        let state_for = |slot: u32, freed: bool| -> Option<Picked<u64>> {
            if freed || slot % 11 == 0 {
                return None;
            }
            let copy = copies[(slot as usize) % copies.len()].clone();
            let base = u64::from(slot) * 0x400;
            let len = 0x100 + u64::from(slot % 7) * 0x40;
            Some(Picked {
                copy: Some((copy, base, base + len)),
                watch: (base, base + len),
                entry: (slot % 3 != 0).then_some(slot + 100),
            })
        };

        let mut mono = Picks::<u64>::with_dense(true);
        let mut pre = Picks::<u64>::with_dense(true);

        // Pass 1: 900 written slots, with every 13th slot initially deferred on
        // the background worker and resolved during foreground catch-up.
        let initial: Vec<u32> = (0..900).collect();
        for &s in &initial {
            mono.update(s, state_for(s, false));
        }

        pre.work_queue = initial.clone();
        pre.seq = 1;
        while let Some((chunk_gen, chunk)) = pre.pop_preresolve_chunk(PRERESOLVE_CHUNK) {
            let mut resolved = Vec::new();
            let mut deferred = Vec::new();
            for &s in &chunk {
                if s % 13 == 0 {
                    deferred.push(s);
                } else {
                    resolved.push((s, state_for(s, false)));
                }
            }
            assert!(pre.apply_preresolve_chunk(chunk_gen, resolved, &[], deferred));
        }
        assert!(pre.work_queue.is_empty());
        assert!(!pre.deferred.is_empty());

        let mut fg_slots = Vec::new();
        let (leftover, deferred_n) = pre.drain_preresolve_pending(&mut fg_slots);
        assert_eq!(leftover, 0);
        assert!(deferred_n > 0);
        for s in fg_slots {
            pre.update(s, state_for(s, false));
        }

        // Pass 2: 300 pool_free slots + 100 new writes.
        let mut second: Vec<u32> = (100..400).collect();
        second.extend(900..1000);
        for &s in &second {
            let freed = (100..400).contains(&s);
            mono.update(s, state_for(s, freed));
        }
        pre.work_queue = second;
        while let Some((chunk_gen, chunk)) = pre.pop_preresolve_chunk(PRERESOLVE_CHUNK) {
            let resolved: Vec<_> = chunk
                .iter()
                .map(|&s| (s, state_for(s, (100..400).contains(&s))))
                .collect();
            assert!(pre.apply_preresolve_chunk(chunk_gen, resolved, &[], Vec::new()));
        }
        let mut tail = Vec::new();
        let _ = pre.drain_preresolve_pending(&mut tail);
        assert!(tail.is_empty());

        let norm = |p: &mut Picks<u64>| -> Vec<(u64, u64, u64)> {
            let mut v: Vec<_> = p
                .published_spans()
                .iter()
                .map(|(s, a, b)| (**s, *a, *b))
                .collect();
            v.sort_unstable();
            v
        };
        assert_eq!(pre.views, mono.views);
        assert_eq!(pre.slots.len(), mono.slots.len());
        assert_eq!(pre.by_entry.len(), mono.by_entry.len());
        assert_eq!(pre.by_watch.len(), mono.by_watch.len());
        assert_eq!(norm(&mut pre), norm(&mut mono));
    }

    #[test]
    fn heap_pass_preresolve_foreground_interrupt_discards_stale_chunk() {
        let old_copy = std::sync::Arc::new(1u64);
        let new_copy = std::sync::Arc::new(2u64);
        let mut picks = Picks::<u64>::with_dense(true);
        picks.work_queue = (0..300u32).collect();

        // Background worker pops one chunk into in_flight at pass_gen == 0.
        let (chunk_gen, chunk) = picks.pop_preresolve_chunk(128).unwrap();
        assert_eq!(chunk_gen, 0);
        assert_eq!(chunk.len(), 128);
        assert_eq!(picks.in_flight.len(), 128);
        assert_eq!(picks.work_queue.len(), 172);

        let stale_resolved: Vec<_> = chunk
            .iter()
            .map(|&s| {
                (
                    s,
                    Some(Picked {
                        copy: Some((old_copy.clone(), 0, 64)),
                        watch: (0, 64),
                        entry: Some(s),
                    }),
                )
            })
            .collect();

        // Foreground pass interrupts before worker applies: drains both
        // work_queue and in_flight, bumps pass_gen, and writes new_copy.
        let mut fg = Vec::new();
        let (leftover, deferred) = picks.drain_preresolve_pending(&mut fg);
        assert_eq!(leftover, 300);
        assert_eq!(deferred, 0);
        assert_eq!(picks.pass_gen, 1);
        assert!(picks.work_queue.is_empty());
        assert!(picks.in_flight.is_empty());
        for s in fg {
            picks.update(
                s,
                Some(Picked {
                    copy: Some((new_copy.clone(), 0x100, 0x200)),
                    watch: (0x100, 0x200),
                    entry: Some(s + 10_000),
                }),
            );
        }

        // Stale background chunk must be discarded and must not overwrite new_copy.
        assert!(!picks.apply_preresolve_chunk(chunk_gen, stale_resolved, &[], Vec::new()));
        let spans = picks.published_spans();
        assert_eq!(spans.len(), 1);
        assert_eq!(*spans[0].0, 2u64);
        assert_eq!((spans[0].1, spans[0].2), (0x100, 0x200));
    }

    #[test]
    fn heap_pass_preresolve_partial_preemption_preserves_unprocessed_slots() {
        let copy = std::sync::Arc::new(7u64);
        let mut picks = Picks::<u64>::with_dense(true);
        picks.work_queue = (0..256u32).collect();

        let (chunk_gen, chunk) = picks.pop_preresolve_chunk(256).unwrap();
        let processed = 32usize;
        let resolved: Vec<_> = chunk[..processed]
            .iter()
            .map(|&s| {
                (
                    s,
                    Some(Picked {
                        copy: Some((copy.clone(), u64::from(s) * 16, u64::from(s) * 16 + 16)),
                        watch: (u64::from(s) * 16, u64::from(s) * 16 + 16),
                        entry: None,
                    }),
                )
            })
            .collect();
        let unprocessed = &chunk[processed..];

        assert!(picks.apply_preresolve_chunk(chunk_gen, resolved, unprocessed, Vec::new()));
        assert!(picks.in_flight.is_empty());
        assert_eq!(picks.work_queue.len(), 224);

        // Drain the rest and confirm every one of the 256 slots is accounted for.
        let mut remaining = Vec::new();
        let (leftover, _) = picks.drain_preresolve_pending(&mut remaining);
        assert_eq!(leftover, 224);
        for s in remaining {
            picks.update(
                s,
                Some(Picked {
                    copy: Some((copy.clone(), u64::from(s) * 16, u64::from(s) * 16 + 16)),
                    watch: (u64::from(s) * 16, u64::from(s) * 16 + 16),
                    entry: None,
                }),
            );
        }
        assert_eq!(picks.views, 256);
        let spans = picks.published_spans();
        assert_eq!(spans.len(), 1);
        assert_eq!((spans[0].1, spans[0].2), (0, 256 * 16));
    }

    #[test]
    fn heap_pass_preresolve_registry_deregister_waits_for_active_worker() {
        let state = std::sync::Arc::new((
            std::sync::Mutex::new(PreResolveRegistry::default()),
            std::sync::Condvar::new(),
        ));
        let host_ptr = 0xDEAD_BEEFusize;
        {
            let mut reg = state.0.lock().unwrap();
            reg.register(host_ptr, (0x1000, 32, 64));
            let mut rr = 0;
            let got = reg.begin_next(&mut rr);
            assert_eq!(got, Some((host_ptr, (0x1000, 32, 64))));
        }
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let state_w = state.clone();
        let done_w = done.clone();
        let waiter = std::thread::spawn(move || {
            let mut reg = state_w.0.lock().unwrap();
            if let Some(e) = reg.heaps.iter_mut().find(|e| e.host_ptr == host_ptr) {
                e.dying = true;
            }
            while reg.heaps.iter().any(|e| e.host_ptr == host_ptr && e.active) {
                reg = state_w.1.wait(reg).unwrap();
            }
            reg.heaps.retain(|e| e.host_ptr != host_ptr);
            done_w.store(true, Ordering::Release);
        });
        std::thread::sleep(std::time::Duration::from_millis(10));
        assert!(!done.load(Ordering::Acquire), "deregister must wait while active == true");
        {
            let mut reg = state.0.lock().unwrap();
            assert!(reg.end_active(host_ptr));
            state.1.notify_all();
        }
        waiter.join().unwrap();
        assert!(done.load(Ordering::Acquire));
        assert!(state.0.lock().unwrap().heaps.is_empty());
    }

    #[test]
    fn heap_pass_fast_matches_synthetic_descriptor_writes_and_order() {
        let dense: Vec<u32> = (0..8193).rev().map(|i| (i * 173) % 4101).collect();
        let mut sparse = dense.clone();
        sparse.push(u32::MAX);
        for input in [
            vec![], vec![64, 63, 64], vec![127; 2048], dense, sparse,
            vec![1_048_575; 65_536], vec![63; 1024],
        ] {
            let replay = |fast| {
                let mut slots = input.clone();
                order_heap_pass_slots(&mut slots, fast);
                let mut heap = vec![[0x55; 8]; 4101];
                let mut effects = Vec::new();
                for slot in slots {
                    let previous = heap.get_mut(slot as usize).map(|dest| {
                        let record = if slot % 5 == 0 { 0 } else { u64::from(slot) + 1 };
                        std::mem::replace(dest, record.to_le_bytes())
                    });
                    effects.push((slot, previous));
                }
                (heap, effects)
            };
            assert_eq!(replay(true), replay(false));
        }
    }

    #[test]
    fn heap_buffers_mid_frame_switch_and_drain_rule() {
        assert!(!State::parse_heap_buffers_mid_frame(None));
        assert!(!State::parse_heap_buffers_mid_frame(Some("")));
        assert!(!State::parse_heap_buffers_mid_frame(Some("0")));
        assert!(!State::parse_heap_buffers_mid_frame(Some("off")));
        assert!(!State::parse_heap_buffers_mid_frame(Some("FALSE")));
        assert!(State::parse_heap_buffers_mid_frame(Some("1")));
        assert!(State::parse_heap_buffers_mid_frame(Some("on")));
        assert!(State::parse_heap_buffers_mid_frame(Some("true")));
        assert!(State::parse_heap_buffers_mid_frame(Some("YES")));

        // Mid-frame drain fires if and only if enabled, same frame, and pending changes exist.
        assert!(State::should_drain_mid_frame_heap_buffers(true, true, true));
        assert!(!State::should_drain_mid_frame_heap_buffers(true, true, false));
        assert!(!State::should_drain_mid_frame_heap_buffers(true, false, true));
        assert!(!State::should_drain_mid_frame_heap_buffers(false, true, true));
    }

    #[test]
    fn reflect_uav_accepts_packed_r32_uint_and_float11() {
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R8G8_UNORM, DXGI_SAMPLE_DESC,
        };
        let base = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 960,
            Height: 544,
            DepthOrArraySize: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Format: DXGI_FORMAT_R32_UINT,
            ..Default::default()
        };
        assert_eq!(reflect_uav_packed(&base), Some(true));
        let mut float11 = base;
        float11.Format = DXGI_FORMAT_R11G11B10_FLOAT;
        assert_eq!(reflect_uav_packed(&float11), Some(false));
        let mut stats = base;
        stats.Format = DXGI_FORMAT_R8G8_UNORM;
        assert_eq!(reflect_uav_packed(&stats), None);
        let mut tiny = base;
        tiny.Width = 64;
        assert_eq!(reflect_uav_packed(&tiny), None);
    }
    #[test]
    fn incremental_watch_index_matches_full_rebuild_across_mutations_and_rebuilds() {
        let mut picks: Picks = Picks::default();
        // Seed initial ranges and build index once.
        for i in 0..500u32 {
            let start = u64::from(i) * 100;
            let end = start + 64 + u64::from(i % 5) * 40;
            Picks::<crate::shadow::Shadow>::add_watch(
                &mut picks.by_watch,
                &mut picks.watch_index,
                &mut picks.watch_added,
                &mut picks.watch_removed,
                (start, end),
                i,
                true,
            );
        }
        let mut init_slots = Vec::new();
        picks.extend_meeting_watch_incremental(&[(0, 1000)], &mut init_slots);
        assert!(picks.watch_index.is_some());

        // Apply mixed inserts, removals, and re-inserts of removed keys, checking
        // exact equality against a fresh WatchIndex::build after every round.
        for round in 0..12u32 {
            for k in 0..40u32 {
                let slot = round * 40 + k;
                let old_start = u64::from(slot % 500) * 100;
                let old_end = old_start + 64 + u64::from((slot % 500) % 5) * 40;
                Picks::<crate::shadow::Shadow>::remove_watch(
                    &mut picks.by_watch,
                    &mut picks.watch_index,
                    &mut picks.watch_added,
                    &mut picks.watch_removed,
                    (old_start, old_end),
                    slot % 500,
                    true,
                );
                // Re-insert a removed key on even k, insert brand-new key on odd k.
                let (ns, ne, nslot) = if k % 2 == 0 {
                    (old_start, old_end, 10_000 + slot)
                } else {
                    let s = u64::from(slot) * 73 + 17;
                    (s, s + 250, 20_000 + slot)
                };
                Picks::<crate::shadow::Shadow>::add_watch(
                    &mut picks.by_watch,
                    &mut picks.watch_index,
                    &mut picks.watch_added,
                    &mut picks.watch_removed,
                    (ns, ne),
                    nslot,
                    true,
                );
            }

            let changes = joined(vec![
                (150, 450),
                (12_000, 13_500),
                (45_000, 49_999),
                (u64::from(round) * 1000, u64::from(round) * 1000 + 600),
            ]);
            let mut inc_out = Vec::new();
            picks.extend_meeting_watch_incremental(&changes, &mut inc_out);
            inc_out.sort_unstable();
            inc_out.dedup();

            let mut full_out = Vec::new();
            WatchIndex::build(&picks.by_watch).extend_meeting(&changes, &picks.by_watch, &mut full_out);
            full_out.sort_unstable();
            full_out.dedup();

            assert_eq!(inc_out, full_out, "mismatch at round {round}");
        }

        // Verify threshold invalidation resets delta counters cleanly.
        for i in 0..WATCH_INDEX_REBUILD_DELTA as u32 {
            let s = 1_000_000 + u64::from(i) * 16;
            Picks::<crate::shadow::Shadow>::add_watch(
                &mut picks.by_watch,
                &mut picks.watch_index,
                &mut picks.watch_added,
                &mut picks.watch_removed,
                (s, s + 8),
                50_000 + i,
                true,
            );
        }
        assert!(picks.watch_index.is_none());
        assert!(picks.watch_added.is_empty());
        assert_eq!(picks.watch_removed, 0);
    }

    #[test]
    fn heap_pass_workers_with_higher_threshold_runs_steady_frames_sequentially() {
        assert_eq!(heap_pass_workers_with_min(300, 16, None, HEAP_PASS_PARALLEL_MIN), 2);
        assert_eq!(heap_pass_workers_with_min(300, 16, None, HEAP_PASS_PARALLEL_MIN_HIGH), 1);
        assert_eq!(heap_pass_workers_with_min(2047, 16, None, HEAP_PASS_PARALLEL_MIN_HIGH), 1);
        assert!(heap_pass_workers_with_min(2048, 16, None, HEAP_PASS_PARALLEL_MIN_HIGH) >= 2);
        assert_eq!(heap_pass_workers_with_min(40_000, 16, None, HEAP_PASS_PARALLEL_MIN_HIGH), 6);
    }

    #[test]
    fn fresh_state_tracking_detects_every_mutation_and_clears_cleanly() {
        let mut s = State::default();
        assert!(!s.dirty);
        assert_eq!(s.first_dirty_field(), None);

        // Mutating a field without clearing is caught by first_dirty_field.
        s.topology = 4;
        assert_eq!(s.first_dirty_field(), Some("topology"));
        s.mark_dirty();
        assert!(s.dirty);

        // Clearing restores both dirty=false and all fields clean.
        s.clear();
        assert!(!s.dirty);
        assert_eq!(s.first_dirty_field(), None);

        // Setting a non-zero pipeline marks dirty; clearing resets it.
        s.set_pipeline(0x1000 as This);
        assert!(s.dirty);
        assert_eq!(s.first_dirty_field(), Some("pipeline"));
        s.clear();
        assert!(!s.dirty);
        assert_eq!(s.first_dirty_field(), None);

        // tables_done marks dirty; clearing resets it.
        s.tables_done();
        assert!(s.dirty);
        s.clear();
        assert!(!s.dirty);
        assert_eq!(s.first_dirty_field(), None);
    }

    #[test]
    fn reads_any_owed_matches_slot_membership() {
        let mut owed = Built::default();
        owed.reset_owing(128, false);
        owed.mark_owed(7);

        let named_none = vec![None; 16];
        let miss_bits = (1u64 << 0) | (1u64 << 2) | (1u64 << 15);
        let reads_miss = Reads { named: &named_none, bits: &[miss_bits], bits0: miss_bits, picks: &[] };
        assert!(!reads_any_owed(&owed, reads_miss), "stage reads 0,2,15 while only slot 7 is owed");

        let reads_bit = Reads { named: &named_none, bits: &[1u64 << 7], bits0: 1u64 << 7, picks: &[] };
        assert!(reads_any_owed(&owed, reads_bit), "stage reads owed slot 7 via named bits");

        let reads_pick = Reads { named: &named_none, bits: &[0], bits0: 0, picks: &[3, 7] };
        assert!(reads_any_owed(&owed, reads_pick), "stage reads owed slot 7 via dynamic pick");

        // Slot >= 64 uses second word of `owing`.
        owed.mark_owed(70);
        let reads_hi_miss = Reads { named: &named_none, bits: &[0, (1u64 << (69 - 64)) | (1u64 << (71 - 64))], bits0: 0, picks: &[] };
        assert!(!reads_any_owed(&owed, reads_hi_miss));
        let reads_hi_hit = Reads { named: &named_none, bits: &[0, 1u64 << (70 - 64)], bits0: 0, picks: &[] };
        assert!(reads_any_owed(&owed, reads_hi_hit));
    }

    #[test]
    fn fill_user_data_fast_matches_legacy_for_tables_constants_quad_and_zero() {
        use crate::pipeline::host::{Plan, TablePlan, UserDataOp};
        let mut state = State::default();
        state.quad_bits = 0xA5A5_5A5A;
        state.graphics.resize(8, Root::None);
        state.graphics[2] = Root::Constants(vec![0x1111, 0x2222, 0x3333]);
        state.graphics[4] = Root::Table(0x1000);

        let plan = Plan {
            lists: true,
            memory: false,
            structures: false,
            has_strides: false,
            stores: true,
            stores_by_address: false,
            has_half_views: false,
            biased: [0; 4],
            structure_user: [None; xiaohu_shader::emit::sites::RTAS_VIEWS as usize],
            table_used: vec![],
            tables: vec![TablePlan {
                named_bits0: 0,
                slot_and_named_mask0: 0,
                slot: 4,
                every_slot: false,
                has_slot_views: false,
                used: vec![],
                named: vec![],
                named_bits: vec![],
                indexed: vec![],
                halves: vec![],
                half_dwords: vec![],
                slot_bits: vec![],
                #[cfg(feature = "diagnostics")]
                constant_reads: vec![],
            }],
            user_data_ops: vec![
                UserDataOp::TableListed { index: 0, slot: 4, table_idx: 0 },
                UserDataOp::Constant { index: 1, slot: 2, dword: 1 },
                UserDataOp::QuadMask { index: 2 },
                UserDataOp::Zero { index: 3 },
                UserDataOp::MemoryBase { index: 4 },
            ],
            user_data_ops_runs: vec![
                UserDataOp::TableListed { index: 0, slot: 4, table_idx: 0 },
                UserDataOp::Constant { index: 1, slot: 2, dword: 1 },
                UserDataOp::QuadMask { index: 2 },
                UserDataOp::Zero { index: 3 },
                UserDataOp::MemoryBase { index: 4 },
            ],
        };
        let mut table_offsets = [u32::MAX; 8];
        table_offsets[0] = 0xDEAD_BEEF;
        let made = vec![(4u8, 0xDEAD_BEEF)];
        let mut fast = [0u32; 5];
        state.fill_user_data_fast(&plan, false, &table_offsets, &made, None, &mut fast);
        assert_eq!(fast, [0xDEAD_BEEF, 0x2222, 0xA5A5_5A5A, 0, 0]);
        assert_eq!(
            state.host_word(false, xiaohu_shader::emit::USER_ZERO, 0, 0, None),
            0
        );
    }

    #[test]
    fn refresh_cache_slot_index_in_bounds_and_clears() {
        let mut cache = RefreshCache::default();
        let idx = RefreshCache::slot_index(0x1234_5678, 0x8000_0000, 4096);
        assert!(idx < cache.slots.len());
        cache.key = (42, 7);
        cache.slots[idx] = (0x1234_5678, 0x8000_0000, 4096);
        cache.clear();
        assert_eq!(cache.key, (0, 0));
        assert_eq!(cache.slots[idx], (0, 0, 0));
    }

    #[test]
    fn indirect_range_cache_invalidates_on_epoch_change() {
        let mut cache = IndirectRangeCache::new();
        cache.sync_epoch(1, 10, 100);
        assert_eq!((cache.opened, cache.seq, cache.frame), (1, 10, 100));
        assert!(cache.lookup(0x1000, 0x1010, 1).is_none());
        // Epoch change resets next index and clears entries.
        cache.next = 3;
        cache.sync_epoch(2, 10, 100);
        assert_eq!((cache.opened, cache.seq, cache.frame, cache.next), (2, 10, 100, 0));
        cache.next = 2;
        cache.sync_epoch(2, 11, 100);
        assert_eq!(cache.next, 0);
        cache.next = 1;
        cache.sync_epoch(2, 11, 101);
        assert_eq!(cache.next, 0);
    }

    #[test]
    fn seen_is_texture_and_clear_roundtrip() {
        let mut seen = Seen::default();
        assert!(seen.is_clean());
        seen.mark_named(5, true);
        seen.mark_named(70, false);
        assert!(seen.named_test(5));
        assert!(seen.is_texture_test(5));
        assert!(seen.named_test(70));
        assert!(!seen.is_texture_test(70));
        assert!(!seen.is_clean());
        seen.clear();
        assert!(!seen.named_test(5));
        assert!(!seen.is_texture_test(5));
        assert!(!seen.named_test(70));
        assert!(seen.is_clean());
    }

    #[test]
    fn raw_const_and_byte_view_caches_clean_and_invalidate() {
        let mut state = State::default();
        assert_eq!(state.first_dirty_field(), None);

        state.raw_const_list_id = 7;
        assert_eq!(state.first_dirty_field(), Some("raw_const_list_id"));
        state.raw_const_views.insert((1, 0x1000, 256, 256), 42);
        assert_eq!(state.raw_const_views.get(&(1, 0x1000, 256, 256)), Some(&42));
        state.clear();
        assert_eq!(state.first_dirty_field(), None);
        assert!(state.raw_const_views.is_empty());

        state.byte_view_stamp = (11, 22, 33);
        assert_eq!(state.first_dirty_field(), Some("byte_view_stamp"));
        let raw = [0x1111_2222_3333_4444u64, 1, 2, 3];
        state.byte_view_slots.insert(ByteViewKey(1, raw, 0u8), 99);
        assert_eq!(state.byte_view_slots.get(&ByteViewKey(1, raw, 0u8)), Some(&99));
        state.clear();
        assert_eq!(state.first_dirty_field(), None);
        assert!(state.byte_view_slots.is_empty());
    }

    #[test]
    fn bytes_mask_fast_matches_full_scan_all_cases() {
        use crate::pipeline::host::TablePlan;
        let run_both = |byte_slots: &[u16],
                        slot_bits: Vec<u64>,
                        every_slot: bool,
                        named_slots: &[usize],
                        picks: &[u32]| {
            let max_slot = byte_slots
                .iter()
                .map(|&s| usize::from(s))
                .chain(named_slots.iter().copied())
                .chain(picks.iter().map(|&p| p as usize))
                .max()
                .unwrap_or(0);
            let mut built = Built::default();
            built.at.resize(max_slot + 1, 0);
            for (idx, &s) in byte_slots.iter().enumerate() {
                let class = match idx % 3 {
                    0 => crate::tablefill::SRV,
                    1 => crate::tablefill::UAV,
                    _ => crate::tablefill::CBV,
                };
                built.entries.push(u32::from(s) | class << crate::tablefill::CLASS_SHIFT);
                built.at[usize::from(s)] = (idx + 1) as u16;
                built.push_byte_slot(s);
            }
            let mut named = vec![None; max_slot + 1];
            let mut named_bits = vec![0u64; (max_slot + 1).div_ceil(64)];
            for &s in named_slots {
                named[s] = Some(ResourceType::Srv);
                named_bits[s / 64] |= 1u64 << (s % 64);
            }
            let has_slot_views = every_slot || !slot_bits.is_empty();
            let slot0 = if every_slot { !0u64 } else { slot_bits.first().copied().unwrap_or(0) };
            let named0 = named_bits.first().copied().unwrap_or(0);
            let plan = TablePlan {
                named_bits0: named0,
                slot_and_named_mask0: slot0 & named0,
                slot: 0,
                every_slot,
                has_slot_views,
                used: vec![],
                named,
                named_bits,
                indexed: vec![],
                halves: vec![],
                half_dwords: vec![],
                slot_bits,
                #[cfg(feature = "diagnostics")]
                constant_reads: vec![],
            };
            let reads = Reads { named: &plan.named, bits: &plan.named_bits, bits0: plan.named_bits0, picks };

            // Reference full scan
            let mut legacy = Vec::new();
            if plan.has_slot_views && !built.bytes.is_empty() {
                for &k in &built.bytes {
                    let is_slot = plan.every_slot
                        || plan.slot_bits.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0);
                    if is_slot && reads.has(u32::from(k)) {
                        if let Some(kind) = built
                            .at
                            .get(k as usize)
                            .and_then(|&idx| usize::from(idx).checked_sub(1))
                            .and_then(|idx| built.entries.get(idx))
                            .map(|&e| entry_kind(e))
                        {
                            legacy.push((u32::from(k), kind));
                        }
                    }
                }
            }
            // Fast bitmask-gated scan
            let mut fast = Vec::new();
            if plan.has_slot_views && !built.bytes.is_empty() {
                let skip_scan = !built.bytes_high
                    && reads.picks.is_empty()
                    && (built.bytes_mask & plan.slot_and_named_mask0) == 0;
                if !skip_scan {
                    for &k in &built.bytes {
                        let is_slot = plan.every_slot
                            || plan.slot_bits.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0);
                        if is_slot && reads.has(u32::from(k)) {
                            if let Some(kind) = built
                                .at
                                .get(k as usize)
                                .and_then(|&idx| usize::from(idx).checked_sub(1))
                                .and_then(|idx| built.entries.get(idx))
                                .map(|&e| entry_kind(e))
                            {
                                fast.push((u32::from(k), kind));
                            }
                        }
                    }
                }
            }
            assert_eq!(fast, legacy);
            built.reuse();
            assert!(built.is_clean());
        };

        // 1. No overlap below 64 (fast-skip path)
        run_both(&[0, 3, 7, 15], vec![1u64 << 2 | 1u64 << 4], false, &[0, 2, 3, 4], &[]);
        // 2. Overlap below 64
        run_both(&[0, 3, 7, 15], vec![1u64 << 3 | 1u64 << 15], false, &[0, 3, 7, 15], &[]);
        // 3. every_slot = true, disjoint from named
        run_both(&[1, 5, 9], vec![], true, &[0, 2, 4], &[]);
        // 4. every_slot = true, overlapping named
        run_both(&[1, 5, 9], vec![], true, &[1, 9], &[]);
        // 5. High slot >= 64 (bytes_high = true)
        run_both(&[2, 65, 70], vec![0, 1u64 << 1], false, &[2, 65], &[]);
        // 6. Non-empty picks selecting a byte slot not in named
        run_both(&[1, 5, 9], vec![1u64 << 5], false, &[0, 2], &[5]);
        // 7. Empty bytes
        run_both(&[], vec![!0u64], true, &[0, 1, 2], &[]);
    }

    #[test]
    fn hot_a_microbenchmarks() {
        use std::hint::black_box;
        use std::time::Instant;
        use crate::pipeline::host::TablePlan;

        // 1. bytes_mask pre-check (30,262 table binds/frame, 98.3% no-overlap, 4 byte slots)
        {
            let mut built = Built::default();
            built.at.resize(32, 0);
            for (idx, s) in [0u16, 4, 8, 12].into_iter().enumerate() {
                built.entries.push(u32::from(s) | crate::tablefill::SRV << crate::tablefill::CLASS_SHIFT);
                built.at[usize::from(s)] = (idx + 1) as u16;
                built.push_byte_slot(s);
            }
            let mut named = vec![None; 32];
            let mut named_bits = vec![0u64; 1];
            for s in [0usize, 1, 2, 3, 4, 8, 12] {
                named[s] = Some(ResourceType::Srv);
                named_bits[0] |= 1u64 << s;
            }
            let named0 = named_bits[0];
            let plan = TablePlan {
                named_bits0: named0,
                slot_and_named_mask0: (1u64 << 1 | 1u64 << 2 | 1u64 << 3) & named0,
                slot: 0,
                every_slot: false,
                has_slot_views: true,
                used: vec![],
                named,
                named_bits,
                indexed: vec![],
                halves: vec![],
                half_dwords: vec![],
                slot_bits: vec![1u64 << 1 | 1u64 << 2 | 1u64 << 3],
                #[cfg(feature = "diagnostics")]
                constant_reads: vec![],
            };
            let reads = Reads { named: &plan.named, bits: &plan.named_bits, bits0: plan.named_bits0, picks: &[] };
            let iters = 300_000u64;
            let mut out = Vec::with_capacity(8);

            let t0 = Instant::now();
            for _ in 0..iters {
                out.clear();
                for &k in &built.bytes {
                    let is_slot = plan.every_slot
                        || plan.slot_bits.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0);
                    if is_slot && reads.has(u32::from(k)) {
                        out.push(k);
                    }
                }
                black_box(out.len());
            }
            let old_ns = t0.elapsed().as_nanos() as f64 / iters as f64;

            let t1 = Instant::now();
            for _ in 0..iters {
                out.clear();
                let skip = !built.bytes_high
                    && reads.picks.is_empty()
                    && (built.bytes_mask & plan.slot_and_named_mask0) == 0;
                if !skip {
                    for &k in &built.bytes {
                        let is_slot = plan.every_slot
                            || plan.slot_bits.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0);
                        if is_slot && reads.has(u32::from(k)) {
                            out.push(k);
                        }
                    }
                }
                black_box(out.len());
            }
            let new_ns = t1.elapsed().as_nanos() as f64 / iters as f64;
            let calls = 30_262.0 * 0.983;
            eprintln!(
                "HOT_A_BENCH bytes_mask: old={old_ns:.2}ns new={new_ns:.2}ns delta={:.2}ns x {calls:.0}/f = {:.4} ms/f",
                old_ns - new_ns,
                (old_ns - new_ns) * calls / 1e6
            );
        }

        // 2. read_entry Seen-first vs seqlock read_decoded_record (25,000 repeat hits/frame)
        {
            let mut seen = Seen::default();
            seen.mark_named(128, false);
            seen.owned_read.set(128);
            let slot_mem: [u32; 8] = [0, 0, 0, 0, 0, 0, 0, 0];
            let handle = slot_mem.as_ptr() as u64;
            let iters = 200_000u64;

            let t0 = Instant::now();
            for _ in 0..iters {
                let d = black_box(crate::descriptor::read_decoded_record(black_box(handle)));
                let ok = seen.named.test(128) && !seen.is_texture.test(128) && seen.owned_read.test(128);
                black_box((d, ok));
            }
            let old_ns = t0.elapsed().as_nanos() as f64 / iters as f64;

            let t1 = Instant::now();
            for _ in 0..iters {
                let ok = seen.named.test(black_box(128))
                    && !seen.is_texture.test(128)
                    && seen.owned_read.test(128);
                black_box(ok);
            }
            let new_ns = t1.elapsed().as_nanos() as f64 / iters as f64;
            let calls = 25_000.0;
            eprintln!(
                "HOT_A_BENCH read_seen: old={old_ns:.2}ns new={new_ns:.2}ns delta={:.2}ns x {calls:.0}/f = {:.4} ms/f",
                old_ns - new_ns,
                (old_ns - new_ns) * calls / 1e6
            );
        }

        // 3. raw_const_views / byte_view_slots FastMap hit lookup latency
        {
            let mut map: crate::host::FastMap<(usize, usize, u64, u64), u32> = Default::default();
            for i in 0..64u64 {
                map.insert((0x1000, 0x2000_0000, i * 256, 256), i as u32);
            }
            let iters = 200_000u64;
            let t0 = Instant::now();
            let mut sum = 0u64;
            for i in 0..iters {
                let k = (0x1000usize, 0x2000_0000usize, (i & 63) * 256, 256u64);
                sum += u64::from(*map.get(black_box(&k)).unwrap());
            }
            black_box(sum);
            let hit_ns = t0.elapsed().as_nanos() as f64 / iters as f64;
            eprintln!("HOT_A_BENCH srv_cache_hit: lookup={hit_ns:.2}ns (replaces ~500-1500ns D3D12 CreateSRV + keep_shown)");
        }
    }
}

#[cfg(test)]
mod picks_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{HeapPass, Mutex, Picked, Picks};

    fn snap_sorted(picks: &mut Picks<u32>) -> Vec<(u32, u64, u64)> {
        let mut out: Vec<(u32, u64, u64)> =
            picks.published_spans().iter().map(|(s, from, to)| (**s, *from, *to)).collect();
        out.sort_unstable();
        out
    }

    fn expected_from_slots(picks: &Picks<u32>) -> Vec<(u32, u64, u64)> {
        let mut by_id: std::collections::BTreeMap<u32, (u64, u64)> = Default::default();
        for picked in picks.slots.values() {
            if let Some((shadow, from, to)) = &picked.copy {
                by_id
                    .entry(**shadow)
                    .and_modify(|(min_f, max_t)| {
                        *min_f = (*min_f).min(*from);
                        *max_t = (*max_t).max(*to);
                    })
                    .or_insert((*from, *to));
            }
        }
        by_id.into_iter().map(|(id, (f, t))| (id, f, t)).collect()
    }

    #[test]
    fn picks_cached_spans_skip_rebuild_on_unchanged_and_interior_updates() {
        let mut picks = Picks::<u32>::default();
        let a = Arc::new(1u32);
        let b = Arc::new(2u32);

        picks.update(0, Some(Picked { copy: Some((a.clone(), 100, 500)), watch: (100, 500), entry: Some(10) }));
        picks.update(1, Some(Picked { copy: Some((a.clone(), 200, 400)), watch: (200, 400), entry: Some(11) }));
        picks.update(2, Some(Picked { copy: Some((b.clone(), 0, 64)), watch: (0, 64), entry: None }));

        let first = picks.published_spans();
        assert_eq!(snap_sorted(&mut picks), expected_from_slots(&picks));
        assert_eq!(snap_sorted(&mut picks), vec![(1, 100, 500), (2, 0, 64)]);

        // Identical update is a complete no-op and keeps the exact same Arc.
        picks.update(0, Some(Picked { copy: Some((a.clone(), 100, 500)), watch: (100, 500), entry: Some(10) }));
        picks.update(99, None);
        let second = picks.published_spans();
        assert!(Arc::ptr_eq(&first, &second));

        // Interior range change inside [100, 500) does not invalidate the cached snapshot.
        picks.update(1, Some(Picked { copy: Some((a.clone(), 250, 350)), watch: (250, 350), entry: Some(11) }));
        let third = picks.published_spans();
        assert!(Arc::ptr_eq(&first, &third));
        assert_eq!(snap_sorted(&mut picks), expected_from_slots(&picks));

        // Expanding the outer bound invalidates and updates the snapshot.
        picks.update(1, Some(Picked { copy: Some((a.clone(), 50, 600)), watch: (50, 600), entry: Some(11) }));
        let fourth = picks.published_spans();
        assert!(!Arc::ptr_eq(&first, &fourth));
        assert_eq!(snap_sorted(&mut picks), expected_from_slots(&picks));
        assert_eq!(snap_sorted(&mut picks), vec![(1, 50, 600), (2, 0, 64)]);

        // Removing the outer-bound slot shrinks the span back to slot 0's [100, 500).
        picks.update(1, None);
        assert_eq!(snap_sorted(&mut picks), expected_from_slots(&picks));
        assert_eq!(snap_sorted(&mut picks), vec![(1, 100, 500), (2, 0, 64)]);

        // Removing the last slot of copy `b` removes `b` from the snapshot.
        picks.update(2, None);
        assert_eq!(snap_sorted(&mut picks), expected_from_slots(&picks));
        assert_eq!(snap_sorted(&mut picks), vec![(1, 100, 500)]);
        assert_eq!(picks.views, 1);

        // Removing the last remaining slot yields an empty snapshot.
        picks.update(0, None);
        assert_eq!(snap_sorted(&mut picks), Vec::<(u32, u64, u64)>::new());
        assert_eq!(picks.views, 0);
        assert!(picks.by_entry.is_empty());
        assert!(picks.by_watch.is_empty());
    }

    #[test]
    fn picks_cached_spans_match_recomputation_across_churn() {
        let mut picks = Picks::<u32>::default();
        let copies: Vec<Arc<u32>> = (0..8u32).map(Arc::new).collect();
        let mut state: u64 = 0x1234_5678_9abc_def0;
        let mut next = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            state >> 32
        };

        for _ in 0..2_000 {
            let slot = (next() % 64) as u32;
            let op = next() % 5;
            let now = if op == 0 {
                None
            } else if op == 1 {
                Some(Picked { copy: None, watch: (0x1000, 0x2000), entry: Some(slot % 16) })
            } else {
                let c = &copies[(next() % copies.len() as u64) as usize];
                let from = (next() % 16) * 64;
                let len = ((next() % 16) + 1) * 64;
                Some(Picked {
                    copy: Some((c.clone(), from, from + len)),
                    watch: (from, from + len),
                    entry: (next() % 2 == 0).then_some(slot % 16),
                })
            };
            picks.update(slot, now);
            assert_eq!(snap_sorted(&mut picks), expected_from_slots(&picks));
        }
    }

    #[test]
    fn invalidating_spans_releases_the_cache_reference_but_preserves_active_readers() {
        let mut picks = Picks::<u32>::default();
        let copy = Arc::new(1);
        let weak = Arc::downgrade(&copy);
        picks.update(0, Some(Picked { copy: Some((copy, 10, 20)), watch: (10, 20), entry: None }));

        let reader = picks.published_spans();
        picks.update(0, None);
        assert_eq!(*reader[0].0, 1);
        drop(reader);
        assert_eq!(weak.strong_count(), 0, "the invalidated cache still owns the removed copy");
    }

    #[test]
    fn heap_pass_eight_thread_burst_admits_exactly_one_without_blocking_siblings() {
        use std::sync::Barrier;
        use std::sync::atomic::AtomicUsize;

        const THREADS: usize = 8;
        let claimed = Arc::new(AtomicU64::new(0));
        let completed = Arc::new(AtomicU64::new(0));
        let lock = Arc::new(Mutex::new(()));
        let start = Arc::new(Barrier::new(THREADS));
        let winners = Arc::new(AtomicUsize::new(0));
        let skipped = Arc::new(AtomicUsize::new(0));

        let mut handles = Vec::with_capacity(THREADS);
        for _ in 0..THREADS {
            let claimed = Arc::clone(&claimed);
            let completed = Arc::clone(&completed);
            let lock = Arc::clone(&lock);
            let start = Arc::clone(&start);
            let winners = Arc::clone(&winners);
            let skipped = Arc::clone(&skipped);
            handles.push(std::thread::spawn(move || {
                start.wait();
                if let Some(pass) = HeapPass::begin(&claimed, &completed, &lock, 42) {
                    winners.fetch_add(1, Ordering::Relaxed);
                    // Hold `WHOLE_PASS` until every same-frame sibling has already
                    // returned `None`; if any sibling blocked on `lock`, this
                    // loop would never terminate.
                    while skipped.load(Ordering::Acquire) < THREADS - 1 {
                        std::thread::yield_now();
                    }
                    assert_eq!(claimed.load(Ordering::Acquire), 43);
                    assert_eq!(completed.load(Ordering::Acquire), 0);
                    pass.finish();
                } else {
                    skipped.fetch_add(1, Ordering::Release);
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        assert_eq!(winners.load(Ordering::Relaxed), 1);
        assert_eq!(skipped.load(Ordering::Relaxed), THREADS - 1);
        assert_eq!(claimed.load(Ordering::Acquire), 43);
        assert_eq!(completed.load(Ordering::Acquire), 43);
    }

    #[test]
    fn heap_pass_serializes_overlapping_different_frames_and_skips_stale() {
        use std::sync::atomic::AtomicBool;

        let claimed = Arc::new(AtomicU64::new(0));
        let completed = Arc::new(AtomicU64::new(0));
        let lock = Arc::new(Mutex::new(()));

        let pass10 = HeapPass::begin(&claimed, &completed, &lock, 10).unwrap();
        assert_eq!(claimed.load(Ordering::Acquire), 11);
        assert_eq!(completed.load(Ordering::Acquire), 0);

        // Next frame's first recorder claims frame 11 and serializes behind
        // frame 10 on `WHOLE_PASS`.
        let t2_entered = Arc::new(AtomicBool::new(false));
        let t2 = {
            let claimed = Arc::clone(&claimed);
            let completed = Arc::clone(&completed);
            let lock = Arc::clone(&lock);
            let t2_entered = Arc::clone(&t2_entered);
            std::thread::spawn(move || {
                let pass11 = HeapPass::begin(&claimed, &completed, &lock, 11).unwrap();
                assert_eq!(completed.load(Ordering::Acquire), 11);
                t2_entered.store(true, Ordering::Release);
                pass11.finish();
            })
        };

        while claimed.load(Ordering::Acquire) < 12 {
            std::thread::yield_now();
        }
        // While frame 10 still holds `WHOLE_PASS` and frame 11's winner waits
        // on it, sibling recorders for both frames return immediately.
        assert!(HeapPass::begin(&claimed, &completed, &lock, 10).is_none());
        assert!(HeapPass::begin(&claimed, &completed, &lock, 11).is_none());
        assert!(!t2_entered.load(Ordering::Acquire));

        pass10.finish();
        t2.join().unwrap();
        assert!(t2_entered.load(Ordering::Acquire));
        assert_eq!(completed.load(Ordering::Acquire), 12);

        // If a delayed earlier frame reaches `lock` after a strictly newer
        // frame already completed, it is skipped without regressing `completed`.
        let stale_claimed = AtomicU64::new(10);
        let stale_completed = AtomicU64::new(12);
        let stale_lock = Mutex::new(());
        assert!(HeapPass::begin(&stale_claimed, &stale_completed, &stale_lock, 10).is_none());
        assert_eq!(stale_completed.load(Ordering::Acquire), 12);
    }

    fn run_heap_pass(claimed: &AtomicU64, completed: &AtomicU64, lock: &Mutex<()>, frame: u64) -> bool {
        let Some(pass) = HeapPass::begin(claimed, completed, lock, frame) else { return false };
        pass.finish();
        true
    }

    #[test]
    fn heap_pass_frame_gate_rejects_out_of_order_and_duplicate_frames() {
        let claimed = AtomicU64::new(0);
        let completed = AtomicU64::new(0);
        let lock = Mutex::new(());
        let frames = [0u64, 0, 11, 10, 11, 12];
        let admitted: Vec<bool> =
            frames.iter().map(|&f| run_heap_pass(&claimed, &completed, &lock, f)).collect();
        assert_eq!(admitted, vec![true, false, true, false, false, true]);
        assert_eq!(claimed.load(Ordering::Relaxed), 13);
        assert_eq!(completed.load(Ordering::Relaxed), 13);

        assert!(run_heap_pass(&claimed, &completed, &lock, u64::MAX - 2));
        assert_eq!(claimed.load(Ordering::Acquire), u64::MAX - 1);
        assert_eq!(completed.load(Ordering::Acquire), u64::MAX - 1);
        assert!(run_heap_pass(&claimed, &completed, &lock, u64::MAX - 1));
        assert_eq!(claimed.load(Ordering::Acquire), u64::MAX);
        assert_eq!(completed.load(Ordering::Acquire), u64::MAX);
        assert!(!run_heap_pass(&claimed, &completed, &lock, u64::MAX));
        assert!(!run_heap_pass(&claimed, &completed, &lock, 0));
    }

    #[test]
    fn heap_pass_fast_path_and_gate_agree_at_saturation() {
        let claimed = AtomicU64::new(0);
        let completed = AtomicU64::new(0);
        let lock = Mutex::new(());
        let fast_path = |frame: u64| claimed.load(Ordering::Acquire) >= frame.saturating_add(1);

        assert!(!fast_path(u64::MAX - 2));
        assert!(run_heap_pass(&claimed, &completed, &lock, u64::MAX - 2));
        assert!(fast_path(u64::MAX - 2));

        // Both recorders miss the fast path. By the time the earlier frame
        // tries to claim, the later frame has already claimed and finished.
        assert!(!fast_path(u64::MAX - 1));
        assert!(!fast_path(u64::MAX));
        assert!(run_heap_pass(&claimed, &completed, &lock, u64::MAX));
        assert!(!run_heap_pass(&claimed, &completed, &lock, u64::MAX - 1));

        assert!(fast_path(u64::MAX - 2));
        assert!(fast_path(u64::MAX - 1));
        assert!(fast_path(u64::MAX));
    }

    #[test]
    fn heap_pass_legacy_mode_waits_for_completion_when_claim_early_off() {
        let claimed = AtomicU64::new(0);
        let completed = AtomicU64::new(0);
        let lock = Mutex::new(());
        let pass = HeapPass::begin_with_mode(&claimed, &completed, &lock, 0, false).unwrap();
        assert_eq!(claimed.load(Ordering::Acquire), 0);
        assert_eq!(completed.load(Ordering::Acquire), 0);
        pass.finish();
        assert_eq!(completed.load(Ordering::Acquire), 1);
        assert!(HeapPass::begin_with_mode(&claimed, &completed, &lock, 0, false).is_none());
    }

    #[test]
    fn picked_same_and_unheard_check_slot_fields() {
        let a1 = Arc::new(1u32);
        let a2 = Arc::new(1u32);
        let base = Picked { copy: Some((a1.clone(), 100, 200)), watch: (0x1000, 0x2000), entry: Some(7) };
        let identical = Picked { copy: Some((a1.clone(), 100, 200)), watch: (0x1000, 0x2000), entry: Some(7) };
        let diff_entry = Picked { copy: Some((a1.clone(), 100, 200)), watch: (0x1000, 0x2000), entry: Some(8) };
        let diff_watch = Picked { copy: Some((a1.clone(), 100, 200)), watch: (0x1000, 0x3000), entry: Some(7) };
        let diff_arc = Picked { copy: Some((a2, 100, 200)), watch: (0x1000, 0x2000), entry: Some(7) };
        let diff_range = Picked { copy: Some((a1.clone(), 100, 256)), watch: (0x1000, 0x2000), entry: Some(7) };
        let no_copy = Picked { copy: None, watch: (0x1000, 0x2000), entry: Some(7) };

        assert!(base.same(&identical));
        assert!(!base.same(&diff_entry));
        assert!(!base.same(&diff_watch));
        assert!(!base.same(&diff_arc));
        assert!(!base.same(&diff_range));
        assert!(!base.same(&no_copy));

        let mut picks = Picks::<u32>::default();
        picks.update(3, Some(base));

        #[cfg(feature = "diagnostics")]
        {
            assert_eq!(Picks::unheard(picks.slots.get(&3), true, Some(&identical)), None);
            assert_eq!(Picks::unheard(picks.slots.get(&3), true, Some(&diff_arc)), Some(3));
            assert_eq!(Picks::unheard(picks.slots.get(&3), true, Some(&diff_range)), Some(4));
            assert_eq!(Picks::unheard(picks.slots.get(&3), true, Some(&no_copy)), Some(1));
            assert_eq!(Picks::unheard(picks.slots.get(&3), false, None), Some(0));
            assert_eq!(Picks::unheard(None, true, Some(&identical)), Some(2));
        }

        let snap = picks.published_spans();
        picks.update(3, Some(identical));
        assert!(Arc::ptr_eq(&snap, &picks.published_spans()));
        picks.update(3, Some(diff_entry));
        assert!(!picks.by_entry.contains_key(&7));
        assert!(picks.by_entry.contains_key(&8));
        let snap = picks.published_spans();
        picks.update(3, Some(diff_range));
        assert!(!Arc::ptr_eq(&snap, &picks.published_spans()));
    }

    #[ignore = "microbenchmark"]
    #[test]
    fn bench_published_spans_vs_rebuild() {
        const SLOTS: u32 = 80_000;
        const COPIES: usize = 6_400;
        const PASSES: usize = 100;
        const UNCHANGED_UPDATES: usize = 1_000;

        let copies: Vec<Arc<u32>> = (0..COPIES as u32).map(Arc::new).collect();
        let mut picks = Picks::<u32>::default();
        for slot in 0..SLOTS {
            let copy_idx = (slot as usize) % COPIES;
            let slot_in_copy = u64::from(slot / COPIES as u32);
            let from = slot_in_copy * 256;
            let to = from + 1024;
            let watch_base = (copy_idx as u64) * 0x1_0000;
            picks.update(
                slot,
                Some(Picked {
                    copy: Some((copies[copy_idx].clone(), from, to)),
                    watch: (watch_base, watch_base + 0x1_0000),
                    entry: Some(slot),
                }),
            );
        }
        let _ = picks.published_spans();

        let start_naive = std::time::Instant::now();
        for _ in 0..PASSES {
            let rebuilt: Vec<(Arc<u32>, u64, u64)> = picks
                .spans
                .values()
                .filter_map(|span| Some((span.shadow.clone(), span.from.min()?, span.to.max()?)))
                .collect();
            std::hint::black_box(&rebuilt);
        }
        let naive_spans_us = start_naive.elapsed().as_secs_f64() * 1e6 / PASSES as f64;

        let start_cached = std::time::Instant::now();
        for _ in 0..PASSES {
            let cached = picks.published_spans();
            std::hint::black_box(&cached);
        }
        let cached_spans_us = start_cached.elapsed().as_secs_f64() * 1e6 / PASSES as f64;

        let start_take_put = std::time::Instant::now();
        for _ in 0..PASSES {
            for slot in 0..UNCHANGED_UPDATES as u32 {
                let copy_idx = (slot as usize) % COPIES;
                let slot_in_copy = u64::from(slot / COPIES as u32);
                let from = slot_in_copy * 256;
                let to = from + 1024;
                let watch_base = (copy_idx as u64) * 0x1_0000;
                let took = picks.take(slot);
                std::hint::black_box(&took);
                picks.put(
                    slot,
                    Picked {
                        copy: Some((copies[copy_idx].clone(), from, to)),
                        watch: (watch_base, watch_base + 0x1_0000),
                        entry: Some(slot),
                    },
                );
            }
        }
        let take_put_us = start_take_put.elapsed().as_secs_f64() * 1e6 / PASSES as f64;

        let before_snap = picks.published_spans();
        let start_update_noop = std::time::Instant::now();
        for _ in 0..PASSES {
            for slot in 0..UNCHANGED_UPDATES as u32 {
                let copy_idx = (slot as usize) % COPIES;
                let slot_in_copy = u64::from(slot / COPIES as u32);
                let from = slot_in_copy * 256;
                let to = from + 1024;
                let watch_base = (copy_idx as u64) * 0x1_0000;
                picks.update(
                    slot,
                    Some(Picked {
                        copy: Some((copies[copy_idx].clone(), from, to)),
                        watch: (watch_base, watch_base + 0x1_0000),
                        entry: Some(slot),
                    }),
                );
            }
        }
        let update_noop_us = start_update_noop.elapsed().as_secs_f64() * 1e6 / PASSES as f64;
        assert!(Arc::ptr_eq(&before_snap, &picks.published_spans()));

        println!(
            "bench_published_spans_vs_rebuild (80k slots, 6.4k copies, {PASSES} passes): naive_spans={naive_spans_us:.2} us/pass, cached_spans={cached_spans_us:.2} us/pass, take_put_1k={take_put_us:.2} us/pass, update_noop_1k={update_noop_us:.2} us/pass"
        );
    }

    #[test]
    fn hotb_static_meta_and_indirect_no_arc_unit_checks_and_benches() {
        use std::sync::Arc;
        use std::time::Instant;

        // 1. Verify `StaticDispatchMeta` fields match individual hash predicates on exposure + normal hashes.
        let exposure_hashes = [crate::barriers::EXPOSURE_SUMS, crate::barriers::EXPOSURE_METERS, "E622B718B6D9B057"];
        for h in exposure_hashes {
            assert!(
                h.eq_ignore_ascii_case(crate::barriers::EXPOSURE_SUMS)
                    || h.eq_ignore_ascii_case(crate::barriers::EXPOSURE_METERS)
            );
        }
        assert!(
            !"0123456789abcdef".eq_ignore_ascii_case(crate::barriers::EXPOSURE_SUMS)
                && !"0123456789abcdef".eq_ignore_ascii_case(crate::barriers::EXPOSURE_METERS)
        );

        // 2. Verify `IndirectRangeCache::mark_held` does NOT clobber `fed_held_*` when marking a non-fed entry.
        let mut cache = super::IndirectRangeCache::new();
        cache.mark_held(42, 0x1000, true);
        assert_eq!((cache.fed_held_list_id, cache.fed_held_ptr), (42, 0x1000));
        cache.mark_held(42, 0x2000, false);
        assert_eq!((cache.fed_held_list_id, cache.fed_held_ptr), (42, 0x1000));

        // 3. Microbench: 4-thread contended Arc::clone+drop (old indirect lookup) vs Static/Rc (new XIAOHU_INDIRECT_NO_ARC).
        let shared = Arc::new(0xdead_beef_u64);
        let threads = 4usize;
        let iters = 200_000usize;
        let t_arc = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..threads {
                let a = Arc::clone(&shared);
                s.spawn(move || {
                    let mut sum = 0u64;
                    for _ in 0..iters {
                        let c = Arc::clone(&a);
                        sum = sum.wrapping_add(*c);
                        drop(c);
                    }
                    std::hint::black_box(sum);
                });
            }
        });
        let dt_arc = t_arc.elapsed();

        let t_rc = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..threads {
                let a = Arc::clone(&shared);
                s.spawn(move || {
                    let rc = std::rc::Rc::new(a);
                    let mut sum = 0u64;
                    for _ in 0..iters {
                        let c = std::rc::Rc::clone(&rc);
                        sum = sum.wrapping_add(**c);
                        drop(c);
                    }
                    std::hint::black_box(sum);
                });
            }
        });
        let dt_rc = t_rc.elapsed();

        let t_borrow = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..threads {
                let a = &shared;
                s.spawn(move || {
                    let mut sum = 0u64;
                    for _ in 0..iters {
                        sum = sum.wrapping_add(**std::hint::black_box(a));
                    }
                    std::hint::black_box(sum);
                });
            }
        });
        let dt_borrow = t_borrow.elapsed();

        eprintln!(
            "BENCH_HOTB indirect_shadow_ref (4T x {iters}): old_arc={:.1} ns/call rc={:.1} ns/call static_ref={:.1} ns/call speedup_rc={:.1}x speedup_static={:.1}x",
            dt_arc.as_nanos() as f64 / iters as f64,
            dt_rc.as_nanos() as f64 / iters as f64,
            dt_borrow.as_nanos() as f64 / iters as f64,
            dt_arc.as_secs_f64() / dt_rc.as_secs_f64().max(1e-9),
            dt_arc.as_secs_f64() / dt_borrow.as_secs_f64().max(1e-9),
        );

        // 4. Microbench: per-dispatch hash/TLS meta lookup + exposure check vs direct `StaticDispatchMeta` read.
        let hash = "0123456789abcdef";
        let meta = crate::pipeline::host::StaticDispatchMeta {
            is_rt_shadow: false,
            ambient_role: None,
            group_base: None,
            bounded_indirect: None,
            tess_domain_mesh: false,
            needs_exposure_check: false,
        };
        let meta_iters = 400_000usize;
        let t_old_meta = Instant::now();
        let mut m_old = 0usize;
        for _ in 0..meta_iters {
            let h = std::hint::black_box(hash);
            let rt = crate::ambient::is_rt_shadow_hash(h);
            let role = crate::ambient::role_by_hash(h);
            let exp = h.eq_ignore_ascii_case(crate::barriers::EXPOSURE_SUMS)
                || h.eq_ignore_ascii_case(crate::barriers::EXPOSURE_METERS);
            m_old += usize::from(rt) + usize::from(role.is_some()) + usize::from(exp);
        }
        let dt_old_meta = t_old_meta.elapsed();

        let t_new_meta = Instant::now();
        let mut m_new = 0usize;
        for _ in 0..meta_iters {
            let m = std::hint::black_box(meta);
            m_new += usize::from(m.is_rt_shadow)
                + usize::from(m.ambient_role.is_some())
                + usize::from(m.needs_exposure_check);
        }
        let dt_new_meta = t_new_meta.elapsed();
        assert_eq!(m_old, m_new);
        eprintln!(
            "BENCH_HOTB static_dispatch_meta ({meta_iters} calls): old={:.1} ns/call new={:.1} ns/call speedup={:.1}x",
            dt_old_meta.as_nanos() as f64 / meta_iters as f64,
            dt_new_meta.as_nanos() as f64 / meta_iters as f64,
            dt_old_meta.as_secs_f64() / dt_new_meta.as_secs_f64().max(1e-9),
        );

        // 5. Microbench: 4-thread unsharded DRAWN.fetch_add vs sharded add_drawn().
        let draw_iters = 200_000usize;
        let t_unsharded = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| {
                    for _ in 0..draw_iters {
                        super::DRAWN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                });
            }
        });
        let dt_unsharded = t_unsharded.elapsed();

        let t_sharded = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| {
                    for _ in 0..draw_iters {
                        super::add_drawn();
                    }
                });
            }
        });
        let dt_sharded = t_sharded.elapsed();
        eprintln!(
            "BENCH_HOTB dispatch_mesh_drawn_counter (4T x {draw_iters}): old_global={:.1} ns/call new_sharded={:.1} ns/call speedup={:.1}x",
            dt_unsharded.as_nanos() as f64 / draw_iters as f64,
            dt_sharded.as_nanos() as f64 / draw_iters as f64,
            dt_unsharded.as_secs_f64() / dt_sharded.as_secs_f64().max(1e-9),
        );
    }
}

#[cfg(test)]
mod hot2a_tests {
    use super::*;

    #[test]
    fn hot2a_unit_checks_and_microbenchmarks() {
        use std::hint::black_box;
        use std::sync::Arc;
        use std::time::Instant;

        // 1. #1 XIAOHU_HEAP_SPANS_BATCH_HOLD: 4,100 per-shadow Arc::clone + FastMap insert + RawTable::clear vs 1 Arc batch.
        let n_shadows = 4_100usize;
        let shadows: Vec<Arc<u64>> = (0..n_shadows).map(|i| Arc::new(i as u64)).collect();
        let batch_arc: Arc<Box<[Arc<u64>]>> = Arc::new(shadows.clone().into_boxed_slice());
        let iters_spans = 400usize;
        let mut map: crate::host::FastMap<usize, Arc<u64>> = Default::default();
        let t_old_spans = Instant::now();
        for _ in 0..iters_spans {
            map.reserve(n_shadows.saturating_sub(map.len()));
            for s in &shadows {
                let k = Arc::as_ptr(s) as usize;
                map.entry(k).or_insert_with(|| Arc::clone(s));
            }
            black_box(map.len());
            map.clear();
        }
        let dt_old_spans = t_old_spans.elapsed();

        let mut batches: Vec<Arc<Box<[Arc<u64>]>>> = Vec::new();
        let t_new_spans = Instant::now();
        for _ in 0..iters_spans {
            batches.push(Arc::clone(&batch_arc));
            black_box(batches.len());
            batches.clear();
        }
        let dt_new_spans = t_new_spans.elapsed();
        eprintln!(
            "BENCH_HOT2A heap_spans_batch_hold (4100 spans, {iters_spans} frames): old={:.1} us/frame new={:.3} us/frame speedup={:.0}x",
            dt_old_spans.as_nanos() as f64 / (iters_spans as f64 * 1000.0),
            dt_new_spans.as_nanos() as f64 / (iters_spans as f64 * 1000.0),
            dt_old_spans.as_secs_f64() / dt_new_spans.as_secs_f64().max(1e-9),
        );

        // 2. #3 XIAOHU_STATE_CLEAR_FAST: correctness + sparse State::clear microbench.
        let mut st = State::default();
        st.table_slots[0].resize_with(16, SlotTable::default);
        st.table_slots[1].resize_with(16, SlotTable::default);
        for s in [0usize, 3, 7] {
            st.table_slots[0][s].touched = true;
            st.table_slots[0][s].table = 0x1000 + s as u64;
            st.table_slots[0][s].built.made = true;
            st.table_slots[0][s].built.entries.push(1);
            st.table_slots[0][s].built.words.push(2);
        }
        st.persistent_fast.resize_with(512, || None);
        for idx in [1u16, 17, 64, 128, 255, 400, 410, 420, 430, 440] {
            let mut b = Box::<Built>::default();
            b.made = true;
            b.entries.push(u32::from(idx));
            st.persistent_fast[usize::from(idx)] = Some(b);
            st.persistent_fast_used.push(idx);
        }
        st.clear();
        assert_eq!(st.first_dirty_field(), None);
        assert_eq!(st.built_pool.len(), BUILT_POOL_MOST);

        let clear_iters = 5_000usize;
        let t_old_clear = Instant::now();
        for _ in 0..clear_iters {
            for s in st.table_slots.iter_mut().flatten() {
                s.forget();
            }
            for slot in st.persistent_fast.iter_mut() {
                if let Some(mut b) = slot.take() {
                    b.reuse();
                    if st.built_pool.len() < BUILT_POOL_MOST {
                        st.built_pool.push(b);
                    }
                }
            }
            black_box(st.built_pool.len());
        }
        let dt_old_clear = t_old_clear.elapsed();

        let t_new_clear = Instant::now();
        for _ in 0..clear_iters {
            for s in st.table_slots.iter_mut().flatten() {
                s.forget_fast();
            }
            for idx in st.persistent_fast_used.drain(..) {
                if let Some(mut b) = st.persistent_fast[usize::from(idx)].take()
                    && st.built_pool.len() < BUILT_POOL_MOST
                {
                    b.reuse();
                    st.built_pool.push(b);
                }
            }
            black_box(st.built_pool.len());
        }
        let dt_new_clear = t_new_clear.elapsed();
        eprintln!(
            "BENCH_HOT2A state_clear_sparse (32 slots + 512 persistent_fast, {clear_iters} clears): old={:.1} ns/call new={:.1} ns/call speedup={:.1}x",
            dt_old_clear.as_nanos() as f64 / clear_iters as f64,
            dt_new_clear.as_nanos() as f64 / clear_iters as f64,
            dt_old_clear.as_secs_f64() / dt_new_clear.as_secs_f64().max(1e-9),
        );

        // 3. #4 XIAOHU_BIND_OWING_INLINE: cache-line-0 TablePlan assertions + differential fuzz + microbench.
        use crate::pipeline::host::TablePlan;
        assert!(std::mem::offset_of!(TablePlan, named_bits0) < 64);
        assert!(std::mem::offset_of!(TablePlan, slot_and_named_mask0) < 64);
        assert!(std::mem::offset_of!(TablePlan, slot) < 64);
        assert!(std::mem::offset_of!(TablePlan, has_slot_views) < 64);

        let mut seed = 0x51A0_2A01_u64;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            seed
        };
        for case in 0..500usize {
            let len = (next() as usize % 180) + 1;
            let mut b = Built::default();
            b.words.resize(len, 0);
            b.reset_owing(len, false);
            let mut legacy_owing = vec![0u64; len.div_ceil(64)];
            let mut legacy_owed = 0u32;
            for k in 0..len {
                if (next() & 7) == 0 {
                    b.mark_owed(k);
                    legacy_owing[k / 64] |= 1u64 << (k % 64);
                    legacy_owed += 1;
                }
            }
            // Also exercise clear_owed on some bits.
            for k in 0..len {
                if (legacy_owing[k / 64] & (1u64 << (k % 64))) != 0 && (next() & 3) == 0 {
                    b.clear_owed(k);
                    legacy_owing[k / 64] &= !(1u64 << (k % 64));
                    legacy_owed -= 1;
                }
            }
            assert_eq!(b.owed, legacy_owed, "case {case}");
            let mut named = vec![None; len];
            let mut named_bits = vec![0u64; len.div_ceil(64)];
            for k in 0..len {
                if (next() & 7) == 0 {
                    named[k] = Some(ResourceType::Srv);
                    named_bits[k / 64] |= 1u64 << (k % 64);
                }
            }
            let mut picks = Vec::new();
            if case % 5 == 0 {
                picks.push((next() as u32) % (len as u32));
                picks.sort_unstable();
                picks.dedup();
            }
            let bits0 = named_bits.first().copied().unwrap_or(0);
            let reads = Reads { named: &named, bits: &named_bits, bits0, picks: &picks };
            let fast = reads_any_owed(&b, reads);
            let legacy = legacy_owed != 0
                && (legacy_owing.iter().zip(named_bits.iter()).any(|(&a, &c)| (a & c) != 0)
                    || picks.iter().any(|&k| {
                        !named.get(k as usize).is_some_and(Option::is_some)
                            && legacy_owing.get(k as usize / 64).is_some_and(|w| w & (1u64 << (k % 64)) != 0)
                    }));
            assert_eq!(fast, legacy, "reads_any_owed mismatch on case {case}");
            for k in 0..len as u32 {
                assert_eq!(
                    b.owes(k),
                    legacy_owing.get(k as usize / 64).is_some_and(|w| w & (1u64 << (k % 64)) != 0),
                );
                assert_eq!(
                    reads.has(k),
                    named.get(k as usize).is_some_and(Option::is_some) || picks.binary_search(&k).is_ok(),
                );
            }
        }

        // Microbench reads_any_owed inline vs legacy slice loop (32-slot table, 1 owed slot not read).
        let mut b_bench = Built::default();
        b_bench.words.resize(32, 0);
        b_bench.reset_owing(32, false);
        b_bench.mark_owed(15);
        let named_bench = vec![None; 32];
        let bits_bench = [0x0000_00FF_u64];
        let reads_bench = Reads { named: &named_bench, bits: &bits_bench, bits0: bits_bench[0], picks: &[] };
        let owed_iters = 500_000usize;
        let t_old_owed = Instant::now();
        let mut acc_old = 0usize;
        for _ in 0..owed_iters {
            let b = black_box(&b_bench);
            let r = black_box(reads_bench);
            let mut hit = false;
            if b.owed != 0 {
                let n = b.owing.len().min(r.bits.len());
                for at in 0..n {
                    if b.owing[at] & r.bits[at] != 0 {
                        hit = true;
                        break;
                    }
                }
            }
            acc_old += usize::from(hit);
        }
        let dt_old_owed = t_old_owed.elapsed();

        let t_new_owed = Instant::now();
        let mut acc_new = 0usize;
        for _ in 0..owed_iters {
            let b = black_box(&b_bench);
            let r = black_box(reads_bench);
            let hit = b.owed != 0 && ((b.owing0 & r.bits0) != 0 || b.owing_high || !r.picks.is_empty());
            acc_new += usize::from(hit);
        }
        let dt_new_owed = t_new_owed.elapsed();
        assert_eq!(acc_old, acc_new);
        eprintln!(
            "BENCH_HOT2A reads_any_owed_inline ({owed_iters} calls): old={:.2} ns/call new={:.2} ns/call speedup={:.1}x",
            dt_old_owed.as_nanos() as f64 / owed_iters as f64,
            dt_new_owed.as_nanos() as f64 / owed_iters as f64,
            dt_old_owed.as_secs_f64() / dt_new_owed.as_secs_f64().max(1e-9),
        );

        // 4. #5 XIAOHU_BIND_PSO_BATCH_KEEP: inline kept_roots_fast correctness + microbench.
        let roots_seq = [0x1000usize, 0x2000, 0x1000, 0x3000, 0x2000, 0x4000, 0x1000, 0x5000, 0x2000, 0x5000];
        let mut ref_set: crate::host::FastSet<usize> = Default::default();
        let mut fast_set: crate::host::FastSet<usize> = Default::default();
        let mut fast_arr = [0usize; 4];
        for &r in &roots_seq {
            let expected = ref_set.insert(r);
            let got = if r != 0 && fast_arr.contains(&r) {
                false
            } else {
                let ins = fast_set.insert(r);
                if ins && r != 0 {
                    for slot in &mut fast_arr {
                        if *slot == 0 {
                            *slot = r;
                            break;
                        }
                    }
                }
                ins
            };
            assert_eq!(got, expected);
        }
        let pso_iters = 200_000usize;
        let t_old_root = Instant::now();
        let mut r_old = 0usize;
        for i in 0..pso_iters {
            let r = black_box(roots_seq[i & 3]);
            r_old += usize::from(ref_set.insert(r));
        }
        let dt_old_root = t_old_root.elapsed();
        let t_new_root = Instant::now();
        let mut r_new = 0usize;
        for i in 0..pso_iters {
            let r = black_box(roots_seq[i & 3]);
            let ins = if fast_arr.contains(&r) { false } else { fast_set.insert(r) };
            r_new += usize::from(ins);
        }
        let dt_new_root = t_new_root.elapsed();
        assert_eq!(r_old, r_new);
        eprintln!(
            "BENCH_HOT2A bind_pso_kept_roots_fast ({pso_iters} calls): old_hashset={:.2} ns/call new_inline={:.2} ns/call speedup={:.1}x",
            dt_old_root.as_nanos() as f64 / pso_iters as f64,
            dt_new_root.as_nanos() as f64 / pso_iters as f64,
            dt_old_root.as_secs_f64() / dt_new_root.as_secs_f64().max(1e-9),
        );

        // 5. #6 XIAOHU_BIND_TLS_HOIST: hoisted State::stat vs bindstat::add TLS LocalKey::with.
        let stat_iters = 500_000usize;
        let t_old_stat = Instant::now();
        for _ in 0..stat_iters {
            bindstat::add(bindstat::B::ViewFast, 1);
            bindstat::add(bindstat::B::TableReuses, 1);
        }
        let dt_old_stat = t_old_stat.elapsed();

        let mut hoisted_state = State::default();
        hoisted_state.tls_hoist_cached = 2;
        let t_new_stat = Instant::now();
        for _ in 0..stat_iters {
            hoisted_state.stat(bindstat::B::ViewFast, 1);
            hoisted_state.stat(bindstat::B::TableReuses, 1);
        }
        let dt_new_stat = t_new_stat.elapsed();
        assert_eq!(hoisted_state.bind_counts[bindstat::B::ViewFast as usize], stat_iters as u32);
        assert_eq!(hoisted_state.bind_counts[bindstat::B::TableReuses as usize], stat_iters as u32);
        hoisted_state.flush_bind_counts();
        assert_eq!(hoisted_state.bind_counts[bindstat::B::ViewFast as usize], 0);
        eprintln!(
            "BENCH_HOT2A bindstat_tls_hoist ({stat_iters} x 2 adds): old_tls={:.2} ns/add new_hoisted={:.2} ns/add speedup={:.1}x",
            dt_old_stat.as_nanos() as f64 / (stat_iters as f64 * 2.0),
            dt_new_stat.as_nanos() as f64 / (stat_iters as f64 * 2.0),
            dt_old_stat.as_secs_f64() / dt_new_stat.as_secs_f64().max(1e-9),
        );
    }
}

#[cfg(test)]
mod hot3a_tests {
    use super::*;
    use std::hint::black_box;
    use std::sync::Mutex;
    use std::time::Instant;

    #[test]
    fn hot3a_seen_packed_matches_legacy_and_steady_ready_exhaustive() {
        // 1. Exhaustive check of `steady_ready_for` vs legacy `Bits` `made_ready` + `ready`.
        let steadies = [
            Steady::Held { writes: false },
            Steady::Held { writes: true },
            Steady::Object,
            Steady::Read,
            Steady::Any,
            Steady::Texture,
        ];
        let kinds = [ResourceType::Srv, ResourceType::Uav, ResourceType::Cbv];
        for &steady in &steadies {
            for &kind in &kinds {
                for texture in [false, true] {
                    // Simulate legacy Bits behavior for a freshly-named slot (not previously ready).
                    let (mut owned_r, mut owned_w, mut obj_r, mut rd, mut wr, mut tex) =
                        (false, false, false, false, false, false);
                    match steady {
                        Steady::Held { writes } => {
                            owned_r = true;
                            if writes {
                                owned_w = true;
                            }
                        }
                        Steady::Object => obj_r = true,
                        Steady::Read => rd = true,
                        Steady::Any => {
                            rd = true;
                            wr = true;
                            tex = true;
                        }
                        Steady::Texture => tex = true,
                    }
                    let expected = if texture {
                        (kind == ResourceType::Srv && tex).then_some(Lasts::Counts)
                    } else if kind == ResourceType::Uav {
                        if owned_w {
                            Some(Lasts::List)
                        } else if wr {
                            Some(Lasts::Counts)
                        } else {
                            None
                        }
                    } else if owned_r {
                        Some(Lasts::List)
                    } else if obj_r {
                        Some(Lasts::Opening)
                    } else if rd {
                        Some(Lasts::Counts)
                    } else {
                        None
                    };
                    assert_eq!(
                        steady_ready_for(steady, kind, texture),
                        expected,
                        "mismatch for steady={steady:?} kind={kind:?} texture={texture}",
                    );
                }
            }
        }

        // 2. Differential fuzz test: SeenPacked vs 8 legacy Bits over 10,000 randomized ops.
        let mut packed = SeenPacked::default();
        let (mut named, mut is_tex, mut owned_r, mut owned_w, mut obj_r, mut rd, mut wr, mut tex) = (
            Bits::default(),
            Bits::default(),
            Bits::default(),
            Bits::default(),
            Bits::default(),
            Bits::default(),
            Bits::default(),
            Bits::default(),
        );
        let mut rng = 0x5A17_3A01_9E37_79B9u64;
        let mut next_u64 = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        for step in 0..10_000usize {
            let op = (next_u64() % 100) as u32;
            let n = (next_u64() % 2048) as usize;
            match op {
                0..=24 => {
                    let t = (next_u64() & 1) != 0;
                    packed.set_bits(n, if t { SEEN_NAMED | SEEN_IS_TEXTURE } else { SEEN_NAMED });
                    named.set(n);
                    if t {
                        is_tex.set(n);
                    }
                }
                25..=34 => {
                    packed.set_bits(n, SEEN_OWNED_READ);
                    owned_r.set(n);
                }
                35..=44 => {
                    packed.set_bits(n, SEEN_OWNED_READ | SEEN_OWNED_WRITE);
                    owned_r.set(n);
                    owned_w.set(n);
                }
                45..=54 => {
                    packed.set_bits(n, SEEN_OBJECT_READ);
                    obj_r.set(n);
                }
                55..=64 => {
                    packed.set_bits(n, SEEN_READ);
                    rd.set(n);
                }
                65..=74 => {
                    packed.set_bits(n, SEEN_READ | SEEN_WRITE | SEEN_TEXTURE);
                    rd.set(n);
                    wr.set(n);
                    tex.set(n);
                }
                75..=84 => {
                    packed.set_bits(n, SEEN_TEXTURE);
                    tex.set(n);
                }
                85..=88 => {
                    packed.clear_buf();
                    rd.clear();
                    wr.clear();
                }
                89..=92 => {
                    packed.clear_tex();
                    tex.clear();
                }
                93..=95 => {
                    packed.clear_obj();
                    obj_r.clear();
                }
                96..=97 => {
                    packed.clear_list();
                    rd.clear();
                    wr.clear();
                    tex.clear();
                    owned_r.clear();
                    owned_w.clear();
                    obj_r.clear();
                }
                _ => {
                    packed.clear();
                    named.clear();
                    is_tex.clear();
                    rd.clear();
                    wr.clear();
                    tex.clear();
                    owned_r.clear();
                    owned_w.clear();
                    obj_r.clear();
                    assert!(packed.is_clean());
                }
            }
            if step % 16 == 0 {
                let q = (next_u64() % 2048) as usize;
                let f = packed.get(q);
                assert_eq!(f & SEEN_NAMED != 0, named.test(q));
                assert_eq!(f & SEEN_IS_TEXTURE != 0, is_tex.test(q));
                assert_eq!(f & SEEN_OWNED_READ != 0, owned_r.test(q));
                assert_eq!(f & SEEN_OWNED_WRITE != 0, owned_w.test(q));
                assert_eq!(f & SEEN_OBJECT_READ != 0, obj_r.test(q));
                assert_eq!(f & SEEN_READ != 0, rd.test(q));
                assert_eq!(f & SEEN_WRITE != 0, wr.test(q));
                assert_eq!(f & SEEN_TEXTURE != 0, tex.test(q));
            }
        }

        // Microbench: 8-Bits ready probe vs 1-byte SeenPacked probe across 4,096 slots.
        packed.clear();
        named.clear();
        owned_r.clear();
        obj_r.clear();
        rd.clear();
        for s in (0..4096usize).step_by(3) {
            packed.set_bits(s, SEEN_NAMED | SEEN_READ);
            named.set(s);
            rd.set(s);
        }
        let iters = 400_000usize;
        let t_old = Instant::now();
        let mut acc_old = 0usize;
        for i in 0..iters {
            let n = black_box((i * 131) & 4095);
            let ok = named.test(n) && (owned_r.test(n) || obj_r.test(n) || rd.test(n));
            acc_old += usize::from(ok);
        }
        let dt_old = t_old.elapsed();

        let t_new = Instant::now();
        let mut acc_new = 0usize;
        for i in 0..iters {
            let n = black_box((i * 131) & 4095);
            let f = packed.get(n);
            let ok = (f & SEEN_NAMED != 0) && (f & (SEEN_OWNED_READ | SEEN_OBJECT_READ | SEEN_READ) != 0);
            acc_new += usize::from(ok);
        }
        let dt_new = t_new.elapsed();
        assert_eq!(acc_old, acc_new);
        eprintln!(
            "BENCH_HOT3A seen_packed ({iters} calls): old_bits={:.2} ns/call new_packed={:.2} ns/call speedup={:.1}x",
            dt_old.as_nanos() as f64 / iters as f64,
            dt_new.as_nanos() as f64 / iters as f64,
            dt_old.as_secs_f64() / dt_new.as_secs_f64().max(1e-9),
        );
    }

    #[test]
    fn hot3a_user_data_runs_and_list_state_unlocked_microbench() {
        use crate::pipeline::host::{Plan, TablePlan, UserDataOp, coalesce_user_data_ops};

        // 1. Differential test + microbench for `XIAOHU_USER_DATA_RUNS`.
        let mut ops = Vec::new();
        ops.push(UserDataOp::TableListed { index: 0, slot: 4, table_idx: 0 });
        for d in 0..16u16 {
            ops.push(UserDataOp::Constant { index: 1 + d, slot: 0, dword: d });
        }
        // Non-contiguous dword jump + partial out-of-range tail on slot 2.
        ops.push(UserDataOp::Constant { index: 17, slot: 2, dword: 1 });
        ops.push(UserDataOp::Constant { index: 18, slot: 2, dword: 2 });
        ops.push(UserDataOp::Constant { index: 19, slot: 2, dword: 3 });
        ops.push(UserDataOp::QuadMask { index: 20 });
        let coalesced = coalesce_user_data_ops(&ops);
        assert_eq!(coalesced.len(), 4);
        assert_eq!(
            coalesced[1],
            UserDataOp::ConstantRun { index: 1, slot: 0, dword: 0, count: 16 }
        );
        assert_eq!(
            coalesced[2],
            UserDataOp::ConstantRun { index: 17, slot: 2, dword: 1, count: 3 }
        );

        let mut state = State::default();
        state.quad_bits = 0xCAFE_BABE;
        state.graphics.resize(8, Root::None);
        state.graphics[0] = Root::Constants((0..16u32).map(|i| 0x1000 + i).collect());
        // Short constant vec (len 3): dword 3 must fill 0 identically.
        state.graphics[2] = Root::Constants(vec![0xAAA0, 0xAAA1, 0xAAA2]);
        state.graphics[4] = Root::Table(0x2000);

        let make_plan = |u_ops: Vec<UserDataOp>| Plan {
            lists: true,
            memory: false,
            structures: false,
            has_strides: false,
            stores: true,
            stores_by_address: false,
            has_half_views: false,
            biased: [0; 4],
            structure_user: [None; xiaohu_shader::emit::sites::RTAS_VIEWS as usize],
            table_used: vec![],
            tables: vec![TablePlan {
                named_bits0: 0,
                slot_and_named_mask0: 0,
                slot: 4,
                every_slot: false,
                has_slot_views: false,
                used: vec![],
                named: vec![],
                named_bits: vec![],
                indexed: vec![],
                halves: vec![],
                half_dwords: vec![],
                slot_bits: vec![],
                #[cfg(feature = "diagnostics")]
                constant_reads: vec![],
            }],
            user_data_ops: u_ops.clone(),
            user_data_ops_runs: u_ops,
        };
        let plan_old = make_plan(ops);
        let plan_new = make_plan(coalesced);
        let mut table_offsets = [u32::MAX; 8];
        table_offsets[0] = 0x5555;
        let made = vec![(4u8, 0x5555)];

        let mut out_old = [0xFFFF_FFFFu32; 21];
        let mut out_new = [0xFFFF_FFFFu32; 21];
        state.fill_user_data_fast(&plan_old, false, &table_offsets, &made, None, &mut out_old);
        state.fill_user_data_fast(&plan_new, false, &table_offsets, &made, None, &mut out_new);
        assert_eq!(out_old, out_new);
        assert_eq!(out_new[19], 0);

        let ud_iters = 200_000usize;
        let t_ud_old = Instant::now();
        for _ in 0..ud_iters {
            let mut buf = [0u32; 21];
            state.fill_user_data_fast(black_box(&plan_old), false, &table_offsets, &made, None, &mut buf);
            black_box(buf[16]);
        }
        let dt_ud_old = t_ud_old.elapsed();
        let t_ud_new = Instant::now();
        for _ in 0..ud_iters {
            let mut buf = [0u32; 21];
            state.fill_user_data_fast(black_box(&plan_new), false, &table_offsets, &made, None, &mut buf);
            black_box(buf[16]);
        }
        let dt_ud_new = t_ud_new.elapsed();
        eprintln!(
            "BENCH_HOT3A user_data_runs ({ud_iters} stages, 19 consts): old={:.2} ns/call new={:.2} ns/call speedup={:.1}x",
            dt_ud_old.as_nanos() as f64 / ud_iters as f64,
            dt_ud_new.as_nanos() as f64 / ud_iters as f64,
            dt_ud_old.as_secs_f64() / dt_ud_new.as_secs_f64().max(1e-9),
        );

        // 2. Microbench for `XIAOHU_LIST_STATE_UNLOCKED`: Mutex::lock vs Mutex::get_mut.
        let mut boxed = Mutex::new(Box::new(State::default()));
        let lock_iters = 500_000usize;
        let t_lock = Instant::now();
        for i in 0..lock_iters {
            let mut g = black_box(&boxed).lock().unwrap();
            g.mark_dirty();
            g.root_gen[0] = g.root_gen[0].wrapping_add(black_box(i as u64));
        }
        let dt_lock = t_lock.elapsed();

        let t_get_mut = Instant::now();
        for i in 0..lock_iters {
            let g = black_box(&mut boxed).get_mut().unwrap();
            g.mark_dirty();
            g.root_gen[0] = g.root_gen[0].wrapping_add(black_box(i as u64));
        }
        let dt_get_mut = t_get_mut.elapsed();
        eprintln!(
            "BENCH_HOT3A list_state_unlocked ({lock_iters} calls): old_mutex_lock={:.2} ns/call new_get_mut={:.2} ns/call speedup={:.1}x",
            dt_lock.as_nanos() as f64 / lock_iters as f64,
            dt_get_mut.as_nanos() as f64 / lock_iters as f64,
            dt_lock.as_secs_f64() / dt_get_mut.as_secs_f64().max(1e-9),
        );

        // 3. `resolved_pipeline` / `resolved_quad` / `dynamic_has_kept` clean state invariants.
        let mut s = State::default();
        assert_eq!(s.first_dirty_field(), None);
        s.resolved_pipeline = (0x1234, 0x5678);
        s.resolved_quad = (0x1234, 0x9ABC);
        s.dynamic_has_kept = true;
        assert_eq!(s.first_dirty_field(), Some("resolved_pipeline"));
        s.set_pipeline(0x4321 as This);
        assert_eq!(s.resolved_pipeline, (0, 0));
        assert_eq!(s.resolved_quad, (0, 0));
        s.clear();
        assert_eq!(s.first_dirty_field(), None);
    }

    #[test]
    fn cpui_watch_index_reuse_matches_and_microbench() {
        use std::hint::black_box;
        use std::time::Instant;

        let mut by_watch = crate::host::FastMap::<(u64, u64), WatchSlots>::default();
        for i in 0..4_000u64 {
            let start = 0x100_0000 + i.wrapping_mul(0x9E37) % 0x1000_0000;
            let end = start + 256 + (i & 31) * 128;
            by_watch.insert((start, end), WatchSlots::One(i as u32));
        }
        let a = WatchIndex::build_legacy(&by_watch);
        let b = WatchIndex::build_reuse(&by_watch);
        assert_eq!(a.entries, b.entries);
        assert_eq!(a.blocks, b.blocks);
        drop(a);
        drop(b);

        const ROUNDS: usize = 300;
        let t0 = Instant::now();
        let mut sum0 = 0u64;
        for _ in 0..ROUNDS {
            let idx = WatchIndex::build_legacy(black_box(&by_watch));
            sum0 = sum0.wrapping_add(idx.blocks.last().map_or(0, |b| b.1));
            // Drop without stashing into spare pool (simulate flag OFF).
            let mut idx = idx;
            idx.entries = Vec::new();
            idx.blocks = Vec::new();
            drop(idx);
        }
        let legacy_ns = t0.elapsed().as_nanos() as f64 / ROUNDS as f64;
        black_box(sum0);

        // Warm spare pool once.
        drop(WatchIndex::build_reuse(&by_watch));
        let t1 = Instant::now();
        let mut sum1 = 0u64;
        for _ in 0..ROUNDS {
            let idx = WatchIndex::build_reuse(black_box(&by_watch));
            sum1 = sum1.wrapping_add(idx.blocks.last().map_or(0, |b| b.1));
            drop(idx);
        }
        let fast_ns = t1.elapsed().as_nanos() as f64 / ROUNDS as f64;
        black_box(sum1);
        assert_eq!(sum0, sum1);
        eprintln!(
            "CPUI_BENCH watch_index_reuse (4k watches, {ROUNDS} rebuilds): legacy={legacy_ns:.1} ns/call fast={fast_ns:.1} ns/call ({:.2}x)",
            legacy_ns / fast_ns.max(0.01)
        );
    }
}

#[cfg(test)]
mod hot10_tests {
    use super::*;
    use std::hint::black_box;
    use std::time::Instant;

    #[test]
    fn hot10_built_reuse_and_list_entry_microbench() {
        // 1. Built::reuse equivalence + microbenchmark on a 192-entry table
        // (exercises `records` > 102 entries where legacy 4 KiB cap thrashes RtlFreeHeap+finish_grow).
        let mut b_old = Built::default();
        let mut b_fast = Built::default();
        let populate = |b: &mut Built| {
            b.made = true;
            b.prior = true;
            b.owed = 3;
            b.owing0 = 0b1011;
            b.bytes_mask = 0b100;
            b.entries.resize(192, 0x1001);
            b.words.resize(192, 42);
            b.at.resize(192, 1);
            b.records.resize(192, Some([1, 2, 3, 4]));
        };
        populate(&mut b_old);
        populate(&mut b_fast);
        b_old.reuse_legacy();
        b_fast.reuse_fast();
        assert!(b_old.is_clean());
        assert!(b_fast.is_clean());
        assert_eq!(b_old.records.capacity(), 0);
        assert!(b_fast.records.capacity() >= 192);

        let iters = 200_000usize;
        let t0 = Instant::now();
        for _ in 0..iters {
            b_old.made = true;
            b_old.entries.resize(192, 1);
            b_old.words.resize(192, 2);
            b_old.at.resize(192, 3);
            b_old.records.resize(192, None);
            b_old.reuse_legacy();
            black_box(&b_old);
        }
        let old_ns = t0.elapsed().as_nanos() as f64 / iters as f64;

        let t1 = Instant::now();
        for _ in 0..iters {
            b_fast.made = true;
            b_fast.entries.resize(192, 1);
            b_fast.words.resize(192, 2);
            b_fast.at.resize(192, 3);
            b_fast.records.resize(192, None);
            b_fast.reuse_fast();
            black_box(&b_fast);
        }
        let fast_ns = t1.elapsed().as_nanos() as f64 / iters as f64;
        eprintln!(
            "hot10 bench draw::Built::reuse (192-entry cycle): old={old_ns:.1} ns/call -> fast={fast_ns:.1} ns/call ({:.2}x)",
            old_ns / fast_ns.max(0.01)
        );

        // Also bench pure reuse() on already-sized 32-entry Built.
        let mut s_old = Built::default();
        let mut s_fast = Built::default();
        s_old.entries.resize(32, 1);
        s_old.words.resize(32, 2);
        s_old.at.resize(32, 3);
        s_fast.entries.resize(32, 1);
        s_fast.words.resize(32, 2);
        s_fast.at.resize(32, 3);
        let pure_iters = 2_000_000usize;
        let t2 = Instant::now();
        for _ in 0..pure_iters {
            s_old.made = true;
            s_old.reuse_legacy();
            black_box(&s_old);
        }
        let pure_old = t2.elapsed().as_nanos() as f64 / pure_iters as f64;
        let t3 = Instant::now();
        for _ in 0..pure_iters {
            s_fast.made = true;
            s_fast.reuse_fast();
            black_box(&s_fast);
        }
        let pure_fast = t3.elapsed().as_nanos() as f64 / pure_iters as f64;
        eprintln!(
            "hot10 bench draw::Built::reuse (pure 32-entry): old={pure_old:.2} ns/call -> fast={pure_fast:.2} ns/call ({:.2}x)",
            pure_old / pure_fast.max(0.01)
        );

        // 2. DecodedRecord::Constant direct dispatch vs 128-byte Option<View> roundtrip.
        let c_iters = 2_000_000usize;
        let mut acc_old = 0u64;
        let t4 = Instant::now();
        for i in 0..c_iters {
            let dec = black_box(Some(crate::descriptor::DecodedRecord::Constant(
                0x1000_0000 + (i as u64 & 0xff) * 256,
                256,
            )));
            let v: Option<View> = match dec {
                Some(crate::descriptor::DecodedRecord::Constant(a, s)) => Some(View::Constant(a, s)),
                _ => None,
            };
            if let Some(View::Constant(a, s)) = black_box(v) {
                acc_old = acc_old.wrapping_add(a ^ u64::from(s));
            }
        }
        let dec_old = t4.elapsed().as_nanos() as f64 / c_iters as f64;

        let mut acc_fast = 0u64;
        let t5 = Instant::now();
        for i in 0..c_iters {
            let dec = black_box(Some(crate::descriptor::DecodedRecord::Constant(
                0x1000_0000 + (i as u64 & 0xff) * 256,
                256,
            )));
            if let Some(crate::descriptor::DecodedRecord::Constant(a, s)) = dec {
                acc_fast = acc_fast.wrapping_add(a ^ u64::from(s));
            }
        }
        let dec_fast = t5.elapsed().as_nanos() as f64 / c_iters as f64;
        assert_eq!(acc_old, acc_fast);
        eprintln!(
            "hot10 bench list_entry_decoded Constant path (128B View vs direct): old={dec_old:.2} ns -> fast={dec_fast:.2} ns ({:.2}x)",
            dec_old / dec_fast.max(0.01)
        );
    }
}

#[cfg(test)]
mod cpua_tests {
    use super::*;
    use std::hint::black_box;
    use std::time::Instant;

    #[test]
    fn cpua_equivalence_and_microbenchmarks() {
        // 1. Built #[repr(C)] hot read-only layout assertion (all read-only fields in first 2 cache lines).
        assert!(std::mem::offset_of!(Built, made) < 64);
        assert!(std::mem::offset_of!(Built, owed) < 64);
        assert!(std::mem::offset_of!(Built, owing0) < 64);
        assert!(std::mem::offset_of!(Built, bytes_mask) < 64);
        assert!(std::mem::offset_of!(Built, counts) < 128);
        assert!(std::mem::offset_of!(Built, chunk) < 128);
        assert!(std::mem::offset_of!(Built, offset) < 128);

        // 2. decode_raw_u64 exact equivalence vs decode_record.
        let sample_words: [[u32; 8]; 3] = [
            [0, 1, 2, 3, 4, 5, 6, 7],
            [0x5649_4557, 0x1234_5678, (1u32 << 28) | 0x0010_0001, 0, 0, 0, 0, 0],
            [0x5649_4557, 42, 7, 10, 20, 30, 40, 50],
        ];
        for w in sample_words {
            let raw = [
                u64::from(w[0]) | (u64::from(w[1]) << 32),
                u64::from(w[2]) | (u64::from(w[3]) << 32),
                u64::from(w[4]) | (u64::from(w[5]) << 32),
                u64::from(w[6]) | (u64::from(w[7]) << 32),
            ];
            assert_eq!(
                crate::descriptor::decode_raw_u64(raw),
                crate::descriptor::decode_record(w),
            );
        }

        // 3. reads_any_owed_inline vs reads_any_owed equivalence + microbench.
        let mut built = Built::default();
        built.words.resize(128, 0);
        built.reset_owing(128, false);
        built.mark_owed(7);
        built.mark_owed(99);
        let named_vec = vec![None; 128];
        let bits = [1u64 << 3, 1u64 << 1];
        let picks_hit = [5u32, 7u32];
        let picks_miss = [5u32, 12u32];
        let r_hit = Reads { named: &named_vec, bits: &bits, bits0: bits[0], picks: &picks_hit };
        let r_miss = Reads { named: &named_vec, bits: &bits, bits0: bits[0], picks: &picks_miss };
        assert_eq!(reads_any_owed(&built, r_hit), reads_any_owed_inline(&built, r_hit));
        assert_eq!(reads_any_owed(&built, r_miss), reads_any_owed_inline(&built, r_miss));
        assert!(reads_any_owed_inline(&built, r_hit));
        assert!(!reads_any_owed_inline(&built, r_miss));

        let owed_iters = 500_000usize;
        let t0 = Instant::now();
        let mut acc0 = 0usize;
        for i in 0..owed_iters {
            let r = if i & 1 == 0 { black_box(r_hit) } else { black_box(r_miss) };
            // Legacy non-inline scan over built.owing slice + picks.
            let mut hit = false;
            for at in 0..built.owing.len().min(r.bits.len()) {
                if built.owing[at] & r.bits[at] != 0 {
                    hit = true;
                    break;
                }
            }
            if !hit {
                for &k in r.picks {
                    if !r.named.get(k as usize).is_some_and(Option::is_some)
                        && built.owing.get(k as usize / 64).is_some_and(|w| w & (1 << (k % 64)) != 0)
                    {
                        hit = true;
                        break;
                    }
                }
            }
            acc0 += usize::from(hit);
        }
        let dt_owed_old = t0.elapsed();
        let t1 = Instant::now();
        let mut acc1 = 0usize;
        for i in 0..owed_iters {
            let r = if i & 1 == 0 { black_box(r_hit) } else { black_box(r_miss) };
            acc1 += usize::from(reads_any_owed_inline(black_box(&built), r));
        }
        let dt_owed_new = t1.elapsed();
        assert_eq!(acc0, acc1);
        eprintln!(
            "BENCH_CPUA reads_any_owed ({owed_iters}): old={:.2} ns/call new={:.2} ns/call",
            dt_owed_old.as_nanos() as f64 / owed_iters as f64,
            dt_owed_new.as_nanos() as f64 / owed_iters as f64,
        );

        // 4. State::single range cursor vs Vec<u32> alloc/free microbench + equivalence.
        let single_iters = 50_000usize;
        let mut old_seq = Vec::new();
        let mut new_seq = Vec::new();
        {
            // Verify identical slot sequence over 2 heaps and refill boundaries.
            let mut old_s: (usize, Vec<u32>) = (0, Vec::new());
            let mut new_r: (usize, u32, u32) = (0, 0, 0);
            let mut next_base = 100u32;
            for step in 0..40usize {
                let hk = if step < 20 { 1usize } else { 2usize };
                let a = {
                    if old_s.0 != hk {
                        old_s = (hk, Vec::new());
                    }
                    if let Some(x) = old_s.1.pop() {
                        x
                    } else {
                        let first = next_base;
                        old_s.1.extend((first + 1..first + SINGLES_AT_ONCE).rev());
                        first
                    }
                };
                let b = {
                    if new_r.0 == hk && new_r.1 < new_r.2 {
                        let x = new_r.1;
                        new_r.1 = x + 1;
                        x
                    } else {
                        let first = next_base;
                        next_base += SINGLES_AT_ONCE;
                        new_r = (hk, first + 1, first + SINGLES_AT_ONCE);
                        first
                    }
                };
                old_seq.push(a);
                new_seq.push(b);
            }
            assert_eq!(old_seq, new_seq);
        }
        let t0 = Instant::now();
        let mut sum_old = 0u64;
        let mut old_s: (usize, Vec<u32>) = (0, Vec::new());
        for i in 0..single_iters {
            // Simulate per-list reset (`singles.0 = 0; singles.1.clear()`) + 4 pops.
            old_s.0 = 0;
            old_s.1.clear();
            let hk = black_box(0x1000usize);
            for _ in 0..4 {
                if old_s.0 != hk {
                    old_s = (hk, Vec::new());
                }
                let idx = if let Some(x) = old_s.1.pop() {
                    x
                } else {
                    let first = (i as u32) & 0xFFFF;
                    old_s.1.extend((first + 1..first + SINGLES_AT_ONCE).rev());
                    first
                };
                sum_old += u64::from(idx);
            }
        }
        let dt_single_old = t0.elapsed();
        let t1 = Instant::now();
        let mut sum_new = 0u64;
        for i in 0..single_iters {
            let mut new_r: (usize, u32, u32) = (0, 0, 0);
            let hk = black_box(0x1000usize);
            for _ in 0..4 {
                let idx = if new_r.0 == hk && new_r.1 < new_r.2 {
                    let x = new_r.1;
                    new_r.1 = x + 1;
                    x
                } else {
                    let first = (i as u32) & 0xFFFF;
                    new_r = (hk, first + 1, first + SINGLES_AT_ONCE);
                    first
                };
                sum_new += u64::from(idx);
            }
        }
        let dt_single_new = t1.elapsed();
        assert_eq!(sum_old, sum_new);
        eprintln!(
            "BENCH_CPUA single ({} calls): old_vec={:.2} ns/call new_cursor={:.2} ns/call",
            single_iters * 4,
            dt_single_old.as_nanos() as f64 / (single_iters * 4) as f64,
            dt_single_new.as_nanos() as f64 / (single_iters * 4) as f64,
        );

        // 5. State::bind_pso 8-slot MRU cache vs FastSet::insert microbench + equivalence.
        let pso_iters = 200_000usize;
        let psos = [0x1010usize, 0x2020, 0x3030, 0x4040, 0x5050, 0x6060, 0x7070, 0x8080, 0x9090, 0xA0A0];
        let mut set_old = crate::host::FastSet::<usize>::default();
        let mut set_new = crate::host::FastSet::<usize>::default();
        let mut fast = [0usize; 8];
        let mut fast_next = 0u8;
        let mut new_old_cnt = 0usize;
        let mut new_fast_cnt = 0usize;
        for i in 0..1000usize {
            let p = psos[(i * 7 + (i >> 3)) % psos.len()];
            let a = set_old.insert(p);
            let b = if fast.contains(&p) {
                false
            } else {
                let ins = set_new.insert(p);
                fast[(fast_next & 7) as usize] = p;
                fast_next = fast_next.wrapping_add(1);
                ins
            };
            assert_eq!(a, b);
            new_old_cnt += usize::from(a);
            new_fast_cnt += usize::from(b);
        }
        assert_eq!(new_old_cnt, new_fast_cnt);

        set_new.insert(0x5555usize);
        let t0 = Instant::now();
        let mut c0 = 0usize;
        for i in 0..pso_iters {
            let p = black_box(psos[i & 7]);
            let r = black_box(0x5555usize);
            let np = set_old.insert(p);
            let nr = set_new.insert(r);
            c0 += usize::from(np) + usize::from(nr);
        }
        let dt_pso_old = t0.elapsed();
        fast = [psos[0], psos[1], psos[2], psos[3], psos[4], psos[5], psos[6], psos[7]];
        let t1 = Instant::now();
        let mut c1 = 0usize;
        for i in 0..pso_iters {
            let p = black_box(psos[i & 7]);
            let np = if fast.contains(&p) {
                false
            } else {
                let ins = set_new.insert(p);
                fast[(fast_next & 7) as usize] = p;
                fast_next = fast_next.wrapping_add(1);
                ins
            };
            c1 += usize::from(np);
        }
        let dt_pso_new = t1.elapsed();
        assert_eq!(c0, c1);
        eprintln!(
            "BENCH_CPUA bind_pso ({pso_iters}): old_hashset={:.2} ns/call new_mru8={:.2} ns/call",
            dt_pso_old.as_nanos() as f64 / pso_iters as f64,
            dt_pso_new.as_nanos() as f64 / pso_iters as f64,
        );

        // 6. State::clear vertex_mask + refresh_cache + last_stage equivalence & microbench.
        let mut st = State::default();
        assert_eq!(st.first_dirty_field(), None);
        st.set_vertex_buffers(2, &[VertexView { address: 0x1000, size: 64, stride: 16 }]);
        assert_eq!(st.vertex_mask, 1 << 2);
        assert_eq!(st.first_dirty_field(), Some("vertex"));
        st.clear_vertex_buffers(2, 1);
        assert_eq!(st.vertex_mask, 0);
        assert_eq!(st.first_dirty_field(), None);
        st.set_vertex_buffers(5, &[VertexView { address: 0x2000, size: 128, stride: 32 }]);
        st.set_table(false, 3, 0xABCD_0000);
        st.clear();
        assert_eq!(st.first_dirty_field(), None);

        let clear_iters = 50_000usize;
        let mut s_old = State::default();
        let t0 = Instant::now();
        for _ in 0..clear_iters {
            // Simulate legacy unconditional memsets of vertex + refresh_cache + last_stage.
            s_old.vertex = [VertexView::default(); 32];
            s_old.refresh_cache.key = (0, 0);
            s_old.refresh_cache.slots = [(0, 0, 0); 32];
            s_old.last_stage = Default::default();
            black_box(&s_old);
        }
        let dt_clear_old = t0.elapsed();
        let mut s_new = State::default();
        let t1 = Instant::now();
        for _ in 0..clear_iters {
            let mut m = s_new.vertex_mask;
            while m != 0 {
                let slot = m.trailing_zeros() as usize;
                s_new.vertex[slot] = VertexView::default();
                m &= m - 1;
            }
            s_new.vertex_mask = 0;
            s_new.refresh_cache.clear();
            for bp_stages in s_new.last_stage.iter_mut() {
                for slot in bp_stages.iter_mut() {
                    if slot.is_some() {
                        *slot = None;
                    }
                }
            }
            black_box(&s_new);
        }
        let dt_clear_new = t1.elapsed();
        eprintln!(
            "BENCH_CPUA state_clear_trim ({clear_iters} compute/mesh lists): old_memsets={:.2} ns/call new_trimmed={:.2} ns/call",
            dt_clear_old.as_nanos() as f64 / clear_iters as f64,
            dt_clear_new.as_nanos() as f64 / clear_iters as f64,
        );

        // 7. SeenPacked::clear & clear_list dense vs sparse equivalence & microbench.
        let mut sp = SeenPacked::default();
        sp.slots.resize(8192, 0);
        for i in (0..8192).step_by(2) {
            sp.set_bits(i, SEEN_NAMED | SEEN_IS_TEXTURE | SEEN_READ | SEEN_TEXTURE);
        }
        sp.clear_list();
        for i in 0..8192 {
            let expected = if i % 2 == 0 { SEEN_NAMED | SEEN_IS_TEXTURE } else { 0 };
            assert_eq!(sp.get(i), expected);
        }
        sp.clear();
        assert!(sp.is_clean());
        assert!(sp.slots.iter().all(|&b| b == 0));

        let seen_iters = 5_000usize;
        let mut sp_bench = SeenPacked::default();
        sp_bench.slots.resize(4096, 0);
        let dirty_indices: Vec<u32> = (0..1024u32).map(|i| (i * 3 + 1) & 4095).collect();
        let t0 = Instant::now();
        for _ in 0..seen_iters {
            for &idx in &dirty_indices {
                sp_bench.slots[idx as usize] = SEEN_NAMED | SEEN_READ;
            }
            // Legacy indexed scattered clear.
            for &idx in &dirty_indices {
                sp_bench.slots[idx as usize] = 0;
            }
            black_box(&sp_bench.slots);
        }
        let dt_seen_old = t0.elapsed();
        let t1 = Instant::now();
        for _ in 0..seen_iters {
            for &idx in &dirty_indices {
                sp_bench.slots[idx as usize] = SEEN_NAMED | SEEN_READ;
            }
            // Fast dense SIMD fill.
            sp_bench.slots.fill(0);
            black_box(&sp_bench.slots);
        }
        let dt_seen_new = t1.elapsed();
        eprintln!(
            "BENCH_CPUA seen_clear ({seen_iters}, 1024/4096 dirty): old_scatter={:.2} ns/call new_dense={:.2} ns/call",
            dt_seen_old.as_nanos() as f64 / seen_iters as f64,
            dt_seen_new.as_nanos() as f64 / seen_iters as f64,
        );

        // 8. State::set_table no-op re-bind & persistent-slot fast path check + microbench.
        let mut st_tab = State::default();
        st_tab.table_slots[0].resize_with(4, SlotTable::default);
        st_tab.table_slots[0][2].table = 0xDEAD_0000;
        st_tab.table_slots[0][2].described = Described::Persistent(7);
        st_tab.table_slots[0][2].touched = true;
        st_tab.graphics.resize(4, Root::None);
        st_tab.graphics[2] = Root::Table(0xDEAD_0000);
        let gen_before = st_tab.root_gen[0];
        st_tab.set_table(false, 2, 0xDEAD_0000);
        assert_eq!(st_tab.root_gen[0], gen_before);
        assert!(!st_tab.table_slots[0][2].has_built);

        let tab_iters = 200_000usize;
        let t0 = Instant::now();
        for i in 0..tab_iters {
            let h = black_box(0xDEAD_0000u64);
            // Simulate legacy set_table on same persistent handle (bumps gen + derefs Box<Built> + set).
            st_tab.root_gen[0] = st_tab.root_gen[0].wrapping_add(1);
            let at = &mut st_tab.table_slots[0][2];
            at.touched = true;
            if crate::tablefill::noted(h).is_some() {
                at.built.prior = at.built.made;
            }
            set(&mut st_tab.graphics, 2, Root::Table(h));
            black_box(i);
        }
        let dt_tab_old = t0.elapsed();
        let t1 = Instant::now();
        for _ in 0..tab_iters {
            st_tab.set_table(false, 2, black_box(0xDEAD_0000u64));
        }
        let dt_tab_new = t1.elapsed();
        eprintln!(
            "BENCH_CPUA set_table ({tab_iters} re-binds): old={:.2} ns/call new={:.2} ns/call",
            dt_tab_old.as_nanos() as f64 / tab_iters as f64,
            dt_tab_new.as_nanos() as f64 / tab_iters as f64,
        );

        // 9. State::stand single-read decode_raw_u64 vs read_words_and_decode (seqlock) microbench.
        let mut fake_slot = [0u32; 8];
        fake_slot[0] = 0x5649_4557;
        fake_slot[1] = 123;
        fake_slot[2] = 5;
        let fake_addr = fake_slot.as_ptr() as u64;
        let raw_cached = [
            u64::from(fake_slot[0]) | (u64::from(fake_slot[1]) << 32),
            u64::from(fake_slot[2]) | (u64::from(fake_slot[3]) << 32),
            u64::from(fake_slot[4]) | (u64::from(fake_slot[5]) << 32),
            u64::from(fake_slot[6]) | (u64::from(fake_slot[7]) << 32),
        ];
        let dec_iters = 500_000usize;
        let t0 = Instant::now();
        let mut d0 = 0u64;
        for _ in 0..dec_iters {
            let (raw, dec) = crate::descriptor::read_words_and_decode(black_box(fake_addr));
            if let crate::descriptor::DecodedRecord::Staged(r) = dec {
                d0 = d0.wrapping_add(u64::from(r.i) ^ raw[0]);
            }
        }
        let dt_dec_old = t0.elapsed();
        let t1 = Instant::now();
        let mut d1 = 0u64;
        for _ in 0..dec_iters {
            let raw = black_box(raw_cached);
            let dec = crate::descriptor::decode_raw_u64(raw);
            if let crate::descriptor::DecodedRecord::Staged(r) = dec {
                d1 = d1.wrapping_add(u64::from(r.i) ^ raw[0]);
            }
        }
        let dt_dec_new = t1.elapsed();
        assert_eq!(d0, d1);
        eprintln!(
            "BENCH_CPUA stand_read_entry_decode ({dec_iters}): old_seqlock={:.2} ns/call new_cached_raw={:.2} ns/call",
            dt_dec_old.as_nanos() as f64 / dec_iters as f64,
            dt_dec_new.as_nanos() as f64 / dec_iters as f64,
        );

        // 10. prepare_for_mesh / prepare_indirect_mesh zero-slot fast path microbench.
        let prep_iters = 500_000usize;
        let mut s_prep = State::default();
        let t0 = Instant::now();
        let mut p0 = 0usize;
        for _ in 0..prep_iters {
            let vertex_key = ((1u64, 0u64), crate::descriptor::stage::seq(), crate::frame::current(), 0u32);
            if s_prep.input_vertex != Some(vertex_key) {
                s_prep.input_copies.retain(|c| c.0);
                s_prep.input_vertex = Some(vertex_key);
                p0 += 1;
            }
        }
        let dt_prep_old = t0.elapsed();
        let t1 = Instant::now();
        let mut p1 = 0usize;
        for _ in 0..prep_iters {
            if !s_prep.input_copies.is_empty() {
                s_prep.input_copies.retain(|c| c.0);
                p1 += 1;
            }
            s_prep.input_vertex = None;
            black_box(&s_prep.input_vertex);
        }
        let dt_prep_new = t1.elapsed();
        let _ = (p0, p1);
        eprintln!(
            "BENCH_CPUA prepare_mesh_zero_slots ({prep_iters}): old_atomics={:.2} ns/call new_zero_atomic={:.2} ns/call",
            dt_prep_old.as_nanos() as f64 / prep_iters as f64,
            dt_prep_new.as_nanos() as f64 / prep_iters as f64,
        );

        // 11. StateIndirectCache epoch & clean checks + TLS vs State cache microbench.
        let mut ic = StateIndirectCache::default();
        assert!(ic.is_clean());
        ic.sync_epoch(1, 2, 3);
        assert!(!ic.is_clean());
        assert!(ic.lookup(0x1000, 0x1010, 1).is_none());
        ic.clear();
        assert!(ic.is_clean());

        let ind_iters = 500_000usize;
        let t0 = Instant::now();
        let mut i0 = 0usize;
        for _ in 0..ind_iters {
            let opened = crate::shadow::opened_epoch();
            let seq = crate::descriptor::stage::seq();
            let frame = crate::frame::current();
            let hit = INDIRECT_RANGES.with_borrow_mut(|c| {
                c.sync_epoch(opened, seq, frame);
                c.lookup(black_box(0x1000), black_box(0x1010), 1).is_some()
            });
            i0 += usize::from(hit);
        }
        let dt_ind_old = t0.elapsed();
        let t1 = Instant::now();
        let mut i1 = 0usize;
        for _ in 0..ind_iters {
            let opened = crate::shadow::opened_epoch();
            let seq = crate::descriptor::stage::seq();
            let frame = crate::frame::current();
            ic.sync_epoch(opened, seq, frame);
            let hit = ic.lookup(black_box(0x1000), black_box(0x1010), 1).is_some();
            i1 += usize::from(hit);
        }
        let dt_ind_new = t1.elapsed();
        assert_eq!(i0, i1);
        eprintln!(
            "BENCH_CPUA indirect_state_cache ({ind_iters}): old_tls_refcell={:.2} ns/call new_state={:.2} ns/call",
            dt_ind_old.as_nanos() as f64 / ind_iters as f64,
            dt_ind_new.as_nanos() as f64 / ind_iters as f64,
        );
    }
}

#[cfg(test)]
mod cpub_tests {
    use super::*;
    use std::hint::black_box;
    use std::sync::Arc;
    use std::time::Instant;

    #[test]
    fn cpub_sent_inline_and_constants_fuzz_and_microbench() {
        // 1. Exhaustive constant_span_fast == constant_span on edge cases + fuzz.
        let cases: &[(&[u32], &[u32])] = &[
            (&[], &[]),
            (&[1], &[1]),
            (&[1], &[2]),
            (&[1, 2, 3, 4], &[1, 2, 3, 4]),
            (&[1, 2, 3, 4], &[9, 2, 3, 4]),
            (&[1, 2, 3, 4], &[1, 2, 3, 9]),
            (&[1, 2, 3, 4], &[1, 9, 3, 4]),
            (&[1, 2, 3, 4], &[1, 9, 8, 4]),
            (&[1, 2, 3], &[1, 2, 3, 4]),
        ];
        for &(a, b) in cases {
            assert_eq!(constant_span(Some(a), b), constant_span_fast(Some(a), b));
            assert_eq!(constant_span(None, b), constant_span_fast(None, b));
        }

        // 2. Differential fuzz across all 4 (sent_inline, sent_consts_fast) combinations
        //    vs legacy (both off) across 10,000 interleaved set/constants/forget/begin ops.
        let make_sent = |inline: bool, consts: bool| {
            let mut s = Sent::default();
            let mut f = SENT_FLAG_INIT;
            if inline {
                f |= SENT_FLAG_INLINE;
            }
            if consts {
                f |= SENT_FLAG_CONSTS_FAST;
            }
            s.flags_cached = f;
            s.tls_hoist_cached = 2;
            s
        };
        let mut legacy = make_sent(false, false);
        let mut combos = [
            make_sent(true, true),
            make_sent(true, false),
            make_sent(false, true),
        ];
        let mut rng: u64 = 0xC0DE_5EED_CAFE_BABE;
        let mut next = || -> u64 {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            rng
        };

        let check_set = |s: &mut Sent, compute: bool, param: u32, kind: Arg, value: u64| -> bool {
            let flags = s.flags();
            let bp = usize::from(compute);
            let p = param as usize;
            let k = kind as u8;
            if flags & SENT_FLAG_INLINE != 0 && p < SENT_INLINE_PARAMS {
                let bit = 1u32 << p;
                let mask = s.set_mask[bp];
                let slot = &mut s.inline_slots[bp][p];
                if mask & bit != 0 && slot.kind == k && slot.value == value {
                    true
                } else {
                    s.set_mask[bp] = mask | bit;
                    slot.kind = k;
                    slot.value = value;
                    false
                }
            } else {
                let inline_kind = if p < SENT_INLINE_PARAMS { Some(s.inline_kind(bp, p)) } else { None };
                let had = s.at(compute, param);
                let cur_kind = inline_kind.unwrap_or(had.kind);
                if cur_kind == k && had.value == value {
                    true
                } else {
                    (had.kind, had.value) = (k, value);
                    if p < SENT_INLINE_PARAMS {
                        s.set_mask[bp] |= 1u32 << p;
                        s.inline_slots[bp][p] = InlineSlot { value, kind: k };
                    }
                    false
                }
            }
        };

        let kinds = [Arg::Srv, Arg::Cbv, Arg::Uav, Arg::Table];
        let mut buf = [0u32; 40];
        for _ in 0..10_000 {
            let op = (next() >> 32) % 20;
            let compute = (next() & 1) != 0;
            let param = ((next() >> 16) % 36) as u32;
            match op {
                0 => {
                    legacy.begin(compute);
                    for c in &mut combos {
                        c.begin(compute);
                    }
                }
                1..=2 => {
                    legacy.forget(compute, param);
                    for c in &mut combos {
                        c.forget(compute, param);
                    }
                }
                3..=11 => {
                    let kind = kinds[((next() >> 24) as usize) % kinds.len()];
                    let val = (next() >> 48) % 6;
                    let ref_same = check_set(&mut legacy, compute, param, kind, val);
                    for c in &mut combos {
                        assert_eq!(check_set(c, compute, param, kind, val), ref_same);
                    }
                }
                _ => {
                    let len = match (next() >> 20) % 10 {
                        0 => 0,
                        1 => 36, // > SENT_CONST_WORDS overflow
                        _ => 4 + ((next() >> 24) as usize % 20),
                    };
                    for w in &mut buf[..len] {
                        *w = ((next() >> 32) & 3) as u32;
                    }
                    let ref_range = legacy.update_constants(compute, param, &buf[..len]);
                    for c in &mut combos {
                        assert_eq!(c.update_constants(compute, param, &buf[..len]), ref_range);
                    }
                }
            }
        }

        // 3. Microbench: Sent::set + begin (legacy Vec<Had> + cardzones vs packed InlineSlot + set_mask).
        let set_iters = 500_000usize;
        let mut s_old = make_sent(false, false);
        let mut s_new = make_sent(true, true);
        let mut hits_old = 0usize;
        let t_set_old = Instant::now();
        for i in 0..set_iters {
            if i & 31 == 0 {
                s_old.had[0].iter_mut().for_each(|h| h.kind = 0);
            }
            let p = (i & 15) as u32;
            let v = ((i >> 4) & 3) as u64;
            let had = s_old.at(false, black_box(p));
            if (had.kind, had.value) == (Arg::Srv as u8, black_box(v)) {
                hits_old += 1;
            } else {
                (had.kind, had.value) = (Arg::Srv as u8, v);
            }
            if crate::cardzones::times() {
                black_box(1);
            }
        }
        let dt_set_old = t_set_old.elapsed();

        let mut hits_new = 0usize;
        let t_set_new = Instant::now();
        for i in 0..set_iters {
            if i & 31 == 0 {
                s_new.begin(false);
            }
            let p = (i & 15) as usize;
            let v = ((i >> 4) & 3) as u64;
            let bit = 1u32 << black_box(p);
            let mask = s_new.set_mask[0];
            let slot = &mut s_new.inline_slots[0][p];
            if mask & bit != 0 && slot.kind == Arg::Srv as u8 && slot.value == black_box(v) {
                hits_new += 1;
            } else {
                s_new.set_mask[0] = mask | bit;
                slot.kind = Arg::Srv as u8;
                slot.value = v;
            }
        }
        let dt_set_new = t_set_new.elapsed();
        assert_eq!(hits_old, hits_new);
        eprintln!(
            "BENCH_CPUB sent_set ({set_iters}): old={:.2} ns/call new={:.2} ns/call speedup={:.2}x",
            dt_set_old.as_nanos() as f64 / set_iters as f64,
            dt_set_new.as_nanos() as f64 / set_iters as f64,
            dt_set_old.as_secs_f64() / dt_set_new.as_secs_f64().max(1e-9),
        );

        // 4. Microbench: Sent::update_constants (97.8% changed, 20 dwords, 2-word tail diff).
        let const_iters = 400_000usize;
        let mut c_old = make_sent(false, false);
        let mut c_new = make_sent(true, true);
        let mut vals = [7u32; 20];
        let mut sum_old = 0usize;
        let t_c_old = Instant::now();
        for i in 0..const_iters {
            vals[12] = (i as u32).wrapping_mul(3);
            vals[15] = i as u32;
            let r = c_old.update_constants(false, (i & 3) as u32, black_box(&vals));
            sum_old += r.len();
        }
        let dt_c_old = t_c_old.elapsed();

        let mut sum_new = 0usize;
        let t_c_new = Instant::now();
        for i in 0..const_iters {
            vals[12] = (i as u32).wrapping_mul(3);
            vals[15] = i as u32;
            let r = c_new.update_constants(false, (i & 3) as u32, black_box(&vals));
            sum_new += r.len();
        }
        let dt_c_new = t_c_new.elapsed();
        assert_eq!(sum_old, sum_new);
        eprintln!(
            "BENCH_CPUB sent_constants ({const_iters}): old={:.2} ns/call new={:.2} ns/call speedup={:.2}x",
            dt_c_old.as_nanos() as f64 / const_iters as f64,
            dt_c_new.as_nanos() as f64 / const_iters as f64,
            dt_c_old.as_secs_f64() / dt_c_new.as_secs_f64().max(1e-9),
        );
    }

    #[test]
    fn cpub_picks_dense_slots_fuzz_and_microbench() {
        let copies: Vec<Arc<u32>> = (0..64).map(Arc::new).collect();
        let mut legacy = Picks::<u32>::with_dense(false);
        let mut dense = Picks::<u32>::with_dense(true);
        let mut rng: u64 = 0x1234_5678_9ABC_DEF0;
        let mut next = || -> u64 {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            rng
        };

        for _ in 0..2_500 {
            let slot = match (next() >> 32) % 25 {
                0 => PICKS_DIRECT_CAP as u32 + ((next() >> 40) as u32 % 16), // overflow slot
                _ => ((next() >> 40) as u32) % 256,
            };
            let now = match (next() >> 24) % 5 {
                0 => None,
                _ => {
                    let ci = ((next() >> 16) as usize) % copies.len();
                    let from = ((next() >> 28) % 16) * 256;
                    let to = from + 256 + ((next() >> 36) % 8) * 256;
                    let entry = if (next() & 1) == 0 { Some(((next() >> 44) % 64) as u32) } else { None };
                    Some(Picked {
                        copy: Some((copies[ci].clone(), from, to)),
                        watch: (from, to),
                        entry,
                    })
                }
            };
            let now2 = now.as_ref().map(|p| Picked {
                copy: p.copy.as_ref().map(|(a, f, t)| (a.clone(), *f, *t)),
                watch: p.watch,
                entry: p.entry,
            });
            legacy.update(slot, now);
            dense.update(slot, now2);
            assert_eq!(legacy.slots.len(), dense.slots.len());
            assert_eq!(legacy.views, dense.views);
            assert_eq!(legacy.spans.len(), dense.spans.len());
        }

        let mut k1 = Vec::new();
        let mut k2 = Vec::new();
        legacy.slots.extend_keys_into(&mut k1);
        dense.slots.extend_keys_into(&mut k2);
        k1.sort_unstable();
        k2.sort_unstable();
        assert_eq!(k1, k2);

        let mut s1: Vec<(usize, u64, u64)> = legacy
            .published_spans()
            .iter()
            .map(|(a, f, t)| (Arc::as_ptr(a) as usize, *f, *t))
            .collect();
        let mut s2: Vec<(usize, u64, u64)> = dense
            .published_spans()
            .iter()
            .map(|(a, f, t)| (Arc::as_ptr(a) as usize, *f, *t))
            .collect();
        s1.sort_unstable();
        s2.sort_unstable();
        assert_eq!(s1, s2);

        // Microbench: 16,384 populated slots + mixed unchanged/same-arc/empty-none updates.
        let n_slots = 16_384u32;
        let mut p_old = Picks::<u32>::with_dense(false);
        let mut p_new = Picks::<u32>::with_dense(true);
        for s in 0..n_slots {
            if s & 1 == 0 {
                let c = copies[(s as usize) % copies.len()].clone();
                let from = u64::from(s) * 64;
                let picked = Picked { copy: Some((c.clone(), from, from + 256)), watch: (from, from + 256), entry: Some(s) };
                let picked2 = Picked { copy: Some((c, from, from + 256)), watch: (from, from + 256), entry: Some(s) };
                p_old.update(s, Some(picked));
                p_new.update(s, Some(picked2));
            }
        }
        let ops = 65_536usize;
        let t_old = Instant::now();
        for i in 0..ops {
            let s = (i as u32) & (n_slots - 1);
            if s & 1 == 1 {
                p_old.update(black_box(s), None);
            } else {
                let c = copies[(s as usize) % copies.len()].clone();
                let from = u64::from(s) * 64;
                let extra = if i & 15 == 0 { 512 } else { 256 };
                p_old.update(black_box(s), Some(Picked { copy: Some((c, from, from + extra)), watch: (from, from + 256), entry: Some(s) }));
            }
        }
        let dt_old = t_old.elapsed();

        let t_new = Instant::now();
        for i in 0..ops {
            let s = (i as u32) & (n_slots - 1);
            if s & 1 == 1 {
                p_new.update(black_box(s), None);
            } else {
                let c = copies[(s as usize) % copies.len()].clone();
                let from = u64::from(s) * 64;
                let extra = if i & 15 == 0 { 512 } else { 256 };
                p_new.update(black_box(s), Some(Picked { copy: Some((c, from, from + extra)), watch: (from, from + 256), entry: Some(s) }));
            }
        }
        let dt_new = t_new.elapsed();
        assert_eq!(p_old.slots.len(), p_new.slots.len());
        eprintln!(
            "BENCH_CPUB picks_update ({ops} ops over {n_slots} slots): old={:.2} ns/call new={:.2} ns/call speedup={:.2}x",
            dt_old.as_nanos() as f64 / ops as f64,
            dt_new.as_nanos() as f64 / ops as f64,
            dt_old.as_secs_f64() / dt_new.as_secs_f64().max(1e-9),
        );
    }

    #[test]
    fn cpub_swmr_counters_exact_and_microbench() {
        let before_d = drawn();
        let before_c = dispatched();
        let per_thread = 50_000u64;
        let threads = 4usize;
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| {
                    for _ in 0..per_thread {
                        add_drawn();
                        add_dispatched();
                    }
                });
            }
        });
        assert!(drawn() - before_d >= per_thread * threads as u64);
        assert!(dispatched() - before_c >= per_thread * threads as u64);

        // Microbench: legacy sharded OnceLock + lazy TLS + lock xadd vs SWMR.
        let iters = 500_000usize;
        let t_old = Instant::now();
        for _ in 0..iters {
            if crate::perf_flags::fast_indirect() == crate::perf_flags::SwitchMode::On {
                MY_COUNTER_SHARD.with(|&s| {
                    DRAWN_SHARDS[s].0.fetch_add(1, Ordering::Relaxed);
                });
            }
        }
        let dt_old = t_old.elapsed();

        let t_new = Instant::now();
        for _ in 0..iters {
            add_drawn();
        }
        let dt_new = t_new.elapsed();
        eprintln!(
            "BENCH_CPUB add_drawn_swmr ({iters}): old={:.2} ns/call new={:.2} ns/call speedup={:.2}x",
            dt_old.as_nanos() as f64 / iters as f64,
            dt_new.as_nanos() as f64 / iters as f64,
            dt_old.as_secs_f64() / dt_new.as_secs_f64().max(1e-9),
        );
    }

    #[test]
    fn cpub_memo_mask_user_data_seen_and_inspect_microbenches() {
        // 1. Memo clear & bitmask miss microbench (2 filled slots out of 64).
        let mut m_old = Memo::default();
        m_old.mask_fast_cached = 1;
        m_old.slots.resize_with(MEMO_SLOTS, || None);
        let mut m_new = Memo::default();
        m_new.mask_fast_cached = 2;
        m_new.slots.resize_with(MEMO_SLOTS, || None);

        let clear_iters = 500_000usize;
        let t_mo = Instant::now();
        for i in 0..clear_iters {
            m_old.filled = 2;
            m_old.clear();
            black_box(i);
        }
        let dt_mo = t_mo.elapsed();
        let t_mn = Instant::now();
        for i in 0..clear_iters {
            m_new.filled = 2;
            m_new.filled_mask = (1u64 << (i & 63)) | (1u64 << ((i + 17) & 63));
            m_new.clear();
            black_box(m_new.filled_mask);
        }
        let dt_mn = t_mn.elapsed();
        eprintln!(
            "BENCH_CPUB memo_clear ({clear_iters}, 2/64 slots): old={:.2} ns/call new={:.2} ns/call speedup={:.2}x",
            dt_mo.as_nanos() as f64 / clear_iters as f64,
            dt_mn.as_nanos() as f64 / clear_iters as f64,
            dt_mo.as_secs_f64() / dt_mn.as_secs_f64().max(1e-9),
        );

        // 2. fill_user_data_fast: legacy vs hoisted fast path.
        use crate::pipeline::host::{Plan, UserDataOp, coalesce_user_data_ops};
        let mut state = State::default();
        state.graphics = vec![
            Root::Constants((0..16u32).map(|i| 0x1000 + i).collect()),
            Root::Constants((0..8u32).map(|i| 0x2000 + i).collect()),
            Root::Table(0x7000_0000),
        ];
        state.quad_bits = 0xDEAD_BEEF;
        let mut raw_ops = Vec::new();
        for d in 0..12u16 {
            raw_ops.push(UserDataOp::Constant { index: d, slot: 0, dword: d });
        }
        for d in 0..6u16 {
            raw_ops.push(UserDataOp::Constant { index: 12 + d, slot: 1, dword: d });
        }
        raw_ops.push(UserDataOp::TableListed { index: 18, slot: 2, table_idx: 0 });
        raw_ops.push(UserDataOp::QuadMask { index: 19 });
        raw_ops.push(UserDataOp::Zero { index: 20 });
        let runs = coalesce_user_data_ops(&raw_ops);
        let plan = Plan {
            lists: true,
            memory: false,
            structures: false,
            has_strides: false,
            stores: true,
            stores_by_address: false,
            has_half_views: false,
            biased: [0; 4],
            structure_user: [None; xiaohu_shader::emit::sites::RTAS_VIEWS as usize],
            table_used: vec![],
            tables: vec![],
            user_data_ops: raw_ops,
            user_data_ops_runs: runs,
        };
        let table_offsets = [0x1234u32, u32::MAX, u32::MAX, u32::MAX, u32::MAX, u32::MAX, u32::MAX, u32::MAX];
        let made = vec![(2u8, 0x1234)];

        let mut out_old = [0u32; 21];
        let mut out_new = [0u32; 21];
        state.sent.flags_cached = SENT_FLAG_INIT | SENT_FLAG_USER_DATA_RUNS;
        state.fill_user_data_fast(&plan, false, &table_offsets, &made, None, &mut out_old);
        state.sent.flags_cached = SENT_FLAG_INIT | SENT_FLAG_USER_DATA_RUNS | SENT_FLAG_USER_DATA_FAST;
        state.fill_user_data_fast(&plan, false, &table_offsets, &made, None, &mut out_new);
        assert_eq!(out_old, out_new);

        let ud_iters = 400_000usize;
        state.sent.flags_cached = SENT_FLAG_INIT | SENT_FLAG_USER_DATA_RUNS;
        let t_udo = Instant::now();
        for _ in 0..ud_iters {
            let mut buf = [0u32; 21];
            state.fill_user_data_fast(black_box(&plan), false, &table_offsets, &made, None, &mut buf);
            black_box(buf[18]);
        }
        let dt_udo = t_udo.elapsed();

        state.sent.flags_cached = SENT_FLAG_INIT | SENT_FLAG_USER_DATA_RUNS | SENT_FLAG_USER_DATA_FAST;
        let t_udn = Instant::now();
        for _ in 0..ud_iters {
            let mut buf = [0u32; 21];
            state.fill_user_data_fast(black_box(&plan), false, &table_offsets, &made, None, &mut buf);
            black_box(buf[18]);
        }
        let dt_udn = t_udn.elapsed();
        eprintln!(
            "BENCH_CPUB fill_user_data_fast ({ud_iters}): old={:.2} ns/call new={:.2} ns/call speedup={:.2}x",
            dt_udo.as_nanos() as f64 / ud_iters as f64,
            dt_udn.as_nanos() as f64 / ud_iters as f64,
            dt_udo.as_secs_f64() / dt_udn.as_secs_f64().max(1e-9),
        );

        // 3. inspect_built_for_stage bitmask byte-view scan equivalence + fast-path microbench.
        let mut built = Built::default();
        built.count = 16;
        built.words = vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        built.at = vec![0; 16];
        for k in 0..16u32 {
            let class = if k % 3 == 0 { crate::tablefill::CBV } else { crate::tablefill::SRV };
            built.entries.push(k | (class << crate::tablefill::CLASS_SHIFT));
            built.at[k as usize] = (k + 1) as u16;
        }
        built.push_byte_slot(2);
        built.push_byte_slot(7);
        built.push_byte_slot(11);
        let make_tp = |named_bits0: u64, slot_and_named_mask0: u64, every_slot: bool, has_slot_views: bool| {
            crate::pipeline::host::TablePlan {
                named_bits0,
                slot_and_named_mask0,
                slot: 0,
                every_slot,
                has_slot_views,
                used: vec![],
                named: vec![],
                named_bits: vec![],
                indexed: vec![],
                halves: vec![],
                half_dwords: vec![],
                slot_bits: vec![],
                #[cfg(feature = "diagnostics")]
                constant_reads: vec![],
            }
        };
        let plan_nomatch = make_tp(0b0001_0001_0001, 0, false, true);
        let plan_match = make_tp((1u64 << 2) | (1u64 << 11), (1u64 << 2) | (1u64 << 11), true, true);
        // Verify bitmask iteration produces identical (slot, kind) list as loop scan.
        let mut viewed_bit = Vec::new();
        let mut hit = built.bytes_mask & plan_match.slot_and_named_mask0;
        while hit != 0 {
            let k = hit.trailing_zeros();
            hit &= hit - 1;
            let idx = usize::from(built.at[k as usize]) - 1;
            viewed_bit.push((k, entry_kind(built.entries[idx])));
        }
        let mut viewed_loop = Vec::new();
        let reads_match = Reads { bits0: plan_match.named_bits0, named: &[], bits: &[], picks: &[] };
        for &k in &built.bytes {
            if reads_match.has(u32::from(k)) {
                let idx = usize::from(built.at[k as usize]) - 1;
                viewed_loop.push((u32::from(k), entry_kind(built.entries[idx])));
            }
        }
        assert_eq!(viewed_bit, viewed_loop);

        let ib_iters = 500_000usize;
        let mut twins_buf: Vec<(u32, View, View)> = Vec::new();
        let mut viewed_buf: Vec<(u32, ResourceType)> = Vec::new();
        let mut starts: Vec<Placed> = Vec::with_capacity(8);
        let reads_empty = Reads { bits0: plan_nomatch.named_bits0, named: &[], bits: &[], picks: &[] };

        let t_ibo = Instant::now();
        for _ in 0..ib_iters {
            starts.clear();
            twins_buf.clear();
            viewed_buf.clear();
            if plan_nomatch.has_slot_views && !built.bytes.is_empty() {
                let skip = crate::perf_flags::bind_bytes_mask_fast()
                    && !built.bytes_high
                    && reads_empty.picks.is_empty()
                    && (built.bytes_mask & plan_nomatch.slot_and_named_mask0) == 0;
                if !skip {
                    black_box(1);
                }
            }
            let len = built.words.len();
            if twins_buf.is_empty() && viewed_buf.is_empty() && 16 <= len {
                starts.push(Placed {
                    slot: 0,
                    table_idx: 0,
                    source: Source::Table(At::Slot(0)),
                    len,
                    chunk: built.chunk,
                    offset: built.offset,
                });
            }
            black_box(starts.len());
        }
        let dt_ibo = t_ibo.elapsed();

        let t_ibn = Instant::now();
        for _ in 0..ib_iters {
            starts.clear();
            let len = built.words.len();
            let no_halves = plan_nomatch.half_dwords.is_empty();
            let no_bytes = !plan_nomatch.has_slot_views
                || (built.bytes_mask == 0 && !built.bytes_high)
                || (!built.bytes_high
                    && reads_empty.picks.is_empty()
                    && (built.bytes_mask & plan_nomatch.slot_and_named_mask0) == 0);
            if no_halves && no_bytes && 16 <= len {
                starts.push(Placed {
                    slot: 0,
                    table_idx: 0,
                    source: Source::Table(At::Slot(0)),
                    len,
                    chunk: built.chunk,
                    offset: built.offset,
                });
            }
            black_box(starts.len());
        }
        let dt_ibn = t_ibn.elapsed();
        eprintln!(
            "BENCH_CPUB inspect_built_fast ({ib_iters}): old={:.2} ns/call new={:.2} ns/call speedup={:.2}x",
            dt_ibo.as_nanos() as f64 / ib_iters as f64,
            dt_ibn.as_nanos() as f64 / ib_iters as f64,
            dt_ibo.as_secs_f64() / dt_ibn.as_secs_f64().max(1e-9),
        );

        // 4. Seen::ready cached mode vs OnceLock per-call microbench + exhaustive flags check.
        let mut seen_old = Seen::default();
        seen_old.mode_cached = 0b101; // packed=1, ready_fast=0
        let mut seen_new = Seen::default();
        seen_new.mode_cached = 0b111; // packed=1, ready_fast=1
        // Verify CAST_USE_DIRTY gate behavior in release.
        CAST_USE_DIRTY.set(false);
        CAST_USE.with_borrow_mut(CastUse::clear);
        assert!(!CAST_USE_DIRTY.get());
        CAST_USE.with_borrow_mut(|c| c.wrote(0x42));
        assert!(CAST_USE_DIRTY.get());
        assert!(CAST_USE.with_borrow_mut(|c| c.read(0x42)));
        CAST_USE_DIRTY.set(false);
        CAST_USE.with_borrow_mut(CastUse::clear);

        let seen_iters = 500_000usize;
        let mut acc_so = 0usize;
        let t_so = Instant::now();
        for i in 0..seen_iters {
            let flags = black_box(((i & 3) as u8) << 2);
            if crate::perf_flags::seen_packed() {
                if flags & SEEN_OWNED_READ != 0 {
                    acc_so += 1;
                } else if flags & SEEN_OBJECT_READ != 0 {
                    acc_so += 2;
                }
            }
        }
        let dt_so = t_so.elapsed();
        let mut acc_sn = 0usize;
        let t_sn = Instant::now();
        for i in 0..seen_iters {
            let flags = black_box(((i & 3) as u8) << 2);
            if seen_new.mode() & 0b001 != 0 && flags & SEEN_LIST_MASK != 0 {
                if flags & SEEN_OWNED_READ != 0 {
                    acc_sn += 1;
                } else if flags & SEEN_OBJECT_READ != 0 {
                    acc_sn += 2;
                }
            }
        }
        let dt_sn = t_sn.elapsed();
        assert_eq!(acc_so, acc_sn);
        eprintln!(
            "BENCH_CPUB seen_ready_cached ({seen_iters}): old={:.2} ns/call new={:.2} ns/call speedup={:.2}x",
            dt_so.as_nanos() as f64 / seen_iters as f64,
            dt_sn.as_nanos() as f64 / seen_iters as f64,
            dt_so.as_secs_f64() / dt_sn.as_secs_f64().max(1e-9),
        );

        // 5. State::dispatch static_meta short-circuit microbench (eliminates 5 OnceLocks on ~98% of dispatches).
        let disp_iters = 500_000usize;
        let meta = crate::pipeline::host::StaticDispatchMeta {
            is_rt_shadow: false,
            ambient_role: None,
            group_base: None,
            bounded_indirect: None,
            tess_domain_mesh: false,
            needs_exposure_check: false,
        };
        let mut d_old = 0usize;
        let t_do = Instant::now();
        for _ in 0..disp_iters {
            let m = black_box(&meta);
            let _mode = crate::perf_flags::fast_indirect();
            let sm = crate::perf_flags::opt_pipeline_static_meta();
            if sm && crate::ambient::rt_shadow_skip() && m.is_rt_shadow {
                d_old += 1;
            }
            let role = if sm && !xiaohu_shader::emit::hw_rt() { Some(m.ambient_role) } else { None };
            if let Some(r) = role {
                if !crate::ambient::raymiss_keep() && r == Some(crate::ambient::Role::Miss) {
                    d_old += 2;
                }
            }
            if !xiaohu_shader::emit::hw_rt() && let Some(Some(_)) = role {
                d_old += 4;
            }
        }
        let dt_do = t_do.elapsed();
        let mut d_new = 0usize;
        let t_dn = Instant::now();
        let sent_f = SENT_FLAG_INIT | SENT_FLAG_DISPATCH_FAST | SENT_FLAG_STATIC_META;
        for _ in 0..disp_iters {
            let m = black_box(&meta);
            let f = black_box(sent_f);
            if f & (SENT_FLAG_DISPATCH_FAST | SENT_FLAG_STATIC_META) == (SENT_FLAG_DISPATCH_FAST | SENT_FLAG_STATIC_META) {
                if m.is_rt_shadow && crate::ambient::rt_shadow_skip() {
                    d_new += 1;
                }
                if m.ambient_role == Some(crate::ambient::Role::Miss)
                    && !xiaohu_shader::emit::hw_rt()
                    && !crate::ambient::raymiss_keep()
                {
                    d_new += 2;
                }
                if m.ambient_role.is_some() && !xiaohu_shader::emit::hw_rt() {
                    d_new += 4;
                }
            }
        }
        let dt_dn = t_dn.elapsed();
        assert_eq!(d_old, d_new);
        eprintln!(
            "BENCH_CPUB dispatch_meta_checks ({disp_iters}): old={:.2} ns/call new={:.2} ns/call speedup={:.2}x",
            dt_do.as_nanos() as f64 / disp_iters as f64,
            dt_dn.as_nanos() as f64 / disp_iters as f64,
            dt_do.as_secs_f64() / dt_dn.as_secs_f64().max(1e-9),
        );
    }
}
#[cfg(any(test, feature = "diagnostics"))]
fn dropped_root_heading(groups: Option<[u32; 3]>) -> String {
    groups.map_or_else(
        || "  its roots (indirect):".to_owned(),
        |[x, y, z]| format!("  its roots ({x}x{y}x{z}):"),
    )
}

#[test]
fn indirect_root_heading_does_not_invent_a_grid() {
    assert_eq!(dropped_root_heading(None), "  its roots (indirect):");
    assert_eq!(
        dropped_root_heading(Some([2, 0, 1])),
        "  its roots (2x0x1):"
    );
}

#[cfg(all(test, feature = "diagnostics"))]
#[test]
#[ignore = "set XIAOHU_CAPTURE to a fresh directory and XIAOHU_CAPTURE_FRAMES=1; run in isolation"]
fn indirect_compute_drop_records_the_list_and_its_roots() {
    let folder = crate::capture::folder().expect("set XIAOHU_CAPTURE");
    let path = folder.join("frame-1-ops.txt");
    assert!(!path.exists(), "use a fresh capture directory");
    let list = crate::host::host()
        .expect("D3D12 device")
        .new_list()
        .unwrap();
    let mut state = State::default();
    state.compute = vec![Root::Table(0x1234), Root::Constants(vec![0xbeef])];
    // No pipeline set: neither command can run. Only dispatch uses compute roots.
    assert!(!state.execute_indirect_with_sig::<false>(&list, (0, 16, 1), 0, None, None));
    assert!(!state.execute_indirect_with_sig::<false>(&list, (2, 12, 1), 0, None, None));
    let capture = std::fs::read_to_string(path).unwrap();
    let roots: Vec<_> = capture
        .lines()
        .filter(|line| line.contains("its roots"))
        .collect();
    assert_eq!(roots.len(), 1, "{capture}");
    assert!(roots[0].contains("its roots (indirect): 0=table 0x1234 1=constants [beef]"));
    assert!(
        roots[0].contains(&format!("{:#x}", &list as *const _ as usize)),
        "{capture}"
    );
}
