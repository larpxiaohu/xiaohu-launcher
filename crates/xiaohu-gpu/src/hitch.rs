//! Host thread-time overlapping each interval between title presents.
//! A frame boundary splits open calls, including calls on background workers.
use std::cell::Cell;
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

use crate::slowtrace::Total;

const DEFAULT_THRESHOLD_MS: u64 = 33;

static ENABLED: AtomicBool = AtomicBool::new(false);
static THRESHOLD_MS: AtomicU64 = AtomicU64::new(DEFAULT_THRESHOLD_MS);

#[inline]
pub(crate) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

fn parse_threshold_ms(raw: Option<&str>) -> u64 {
    raw.and_then(|s| s.trim().parse::<u64>().ok())
        .map(|ms| ms.clamp(1, 10_000))
        .unwrap_or(DEFAULT_THRESHOLD_MS)
}

thread_local! {
    static BG_ALLOC_DEPTH: Cell<u32> = const { Cell::new(0) };
}

pub(crate) struct BgAllocScope;

impl Drop for BgAllocScope {
    fn drop(&mut self) {
        BG_ALLOC_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

/// Marks the current thread as an off-frame background allocation worker for
/// `XIAOHU_HITCH_EXPLAIN` foreground/background attribution.
#[inline]
#[must_use]
pub(crate) fn bg_alloc_scope() -> BgAllocScope {
    BG_ALLOC_DEPTH.with(|d| d.set(d.get().saturating_add(1)));
    BgAllocScope
}

#[inline]
pub(crate) fn in_bg_alloc() -> bool {
    BG_ALLOC_DEPTH.with(|d| d.get() > 0)
}

#[derive(Clone, Copy)]
pub(crate) enum AllocKind {
    TexHeap,
    HeapGrow,
    BufPlace,
    TexObj,
    BufCommitShared,
    BufCommitCardMap,
    BufCommitUav,
    BufCommitOwned,
}

const ALLOC_KINDS: usize = AllocKind::BufCommitOwned as usize + 1;

impl AllocKind {
    const fn name(self) -> &'static str {
        match self {
            Self::TexHeap => "texture in a heap",
            Self::HeapGrow => "heap",
            Self::BufPlace => "placed buffer",
            Self::TexObj => "texture",
            Self::BufCommitShared => "shared buffer",
            Self::BufCommitCardMap => "card-mapped buffer",
            Self::BufCommitUav => "written buffer",
            Self::BufCommitOwned => "own buffer",
        }
    }
}

/// The memory call that is told of with the frames it began and ended in.
const SLOW_MEMORY_CALL: Duration = Duration::from_millis(2);
/// How many are told of in a run.
const SLOW_MEMORY_CALLS_TOLD: u64 = 4096;

/// One memory call, for [`SLOW_MEMORY_CALL`]: when it began, and in which frame.
#[derive(Clone, Copy)]
struct CallBegan {
    at: Instant,
    frame: u64,
}

impl CallBegan {
    fn now(at: Instant) -> Self {
        Self { at, frame: crate::frame::current() }
    }

    /// Outside the window's lock.
    fn ended(self, what: &'static str, now: Instant) {
        static TOLD: AtomicU64 = AtomicU64::new(0);
        let took = now.saturating_duration_since(self.at);
        if took < SLOW_MEMORY_CALL || TOLD.fetch_add(1, Ordering::Relaxed) >= SLOW_MEMORY_CALLS_TOLD {
            return;
        }
        tracing::info!(
            what,
            us = took.as_micros() as u64,
            background = in_bg_alloc(),
            from_frame = self.frame,
            frame = crate::frame::current(),
            "hitch explainer: a memory call took long"
        );
    }
}

/// Memory given back, on the thread that does it: kept across the release.
pub(crate) struct Giving(CallBegan);

impl Drop for Giving {
    fn drop(&mut self) {
        self.0.ended("release", Instant::now());
    }
}

/// Keep the returned guard across the release of host objects.
#[inline]
#[must_use]
pub(crate) fn giving() -> Option<Giving> {
    ENABLED.load(Ordering::Relaxed).then(|| Giving(CallBegan::now(Instant::now())))
}

pub(crate) fn init() {
    static FLAG: OnceLock<bool> = OnceLock::new();
    let on = crate::perf_flags::env_bool_default_off(
        &FLAG,
        "XIAOHU_HITCH_EXPLAIN",
        "explain title frames over 33 ms",
    );
    ENABLED.store(on, Ordering::Relaxed);
    if on {
        let raw = std::env::var("XIAOHU_HITCH_EXPLAIN_MS").ok();
        let ms = parse_threshold_ms(raw.as_deref());
        THRESHOLD_MS.store(ms, Ordering::Relaxed);
        tracing::info!(threshold_ms = ms, "hitch explainer: cutoff threshold (XIAOHU_HITCH_EXPLAIN_MS)");
        crate::hitch_more::init();
        crate::perf_flags::init_hitch_subphase();
        if crate::perf_flags::hitch_subphase() {
            crate::hitch_subphase::init();
        }
        crate::perf_flags::init_hitch_waits();
        if crate::perf_flags::hitch_waits() {
            crate::hitch_waits::init();
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    HeapPass,
    Pipeline,
    Allocation,
    Paging,
    FileRead,
    ThinSettle,
    Present,
    FenceWait,
    RelayWait,
    Submit,
    ReflexSleep,
    CmdAlloc,
    Audio,
}

const KINDS: usize = Kind::Audio as usize + 1;

#[derive(Clone, Copy)]
pub enum FileReadSource {
    ReadFile,
    Fread,
    Dstorage,
    DstorageStore,
}

const FILE_READ_SOURCES: usize = FileReadSource::DstorageStore as usize + 1;

/// Sub-sources of paging / residency / budget work (logged under `XIAOHU_HITCH_EXPLAIN`).
#[derive(Clone, Copy)]
pub(crate) enum PagingSub {
    Commit,
    Decommit,
    DecommitBg,
    Priority,
    PriorityBg,
    Tiles,
    Budget,
    BudgetBg,
}

const PAGING_SUBS: usize = PagingSub::BudgetBg as usize + 1;

impl PagingSub {
    const fn name(self) -> &'static str {
        match self {
            Self::Commit => "commit",
            Self::Decommit | Self::DecommitBg => "decommit",
            Self::Priority | Self::PriorityBg => "residency priority",
            Self::Tiles => "tile mappings",
            Self::Budget | Self::BudgetBg => "budget question",
        }
    }

    #[inline]
    const fn counts_in_paging_api(self) -> bool {
        !matches!(self, Self::Budget | Self::BudgetBg)
    }

    #[inline]
    pub(crate) fn enter(self) -> Option<PagingGuard> {
        if !ENABLED.load(Ordering::Relaxed) {
            return None;
        }
        let now = Instant::now();
        let mut window = WINDOW.lock().unwrap();
        if self.counts_in_paging_api() {
            let total = &mut window.totals[Kind::Paging as usize];
            total.advance(now);
            total.active += 1;
        }
        let sub = &mut window.paging_subs[self as usize];
        sub.advance(now);
        sub.active += 1;
        Some(PagingGuard(self, CallBegan::now(now)))
    }
}

pub(crate) struct PagingGuard(PagingSub, CallBegan);

impl Drop for PagingGuard {
    fn drop(&mut self) {
        let now = Instant::now();
        let mut window = WINDOW.lock().unwrap();
        if self.0.counts_in_paging_api() {
            let total = &mut window.totals[Kind::Paging as usize];
            total.advance(now);
            total.active -= 1;
        }
        let sub = &mut window.paging_subs[self.0 as usize];
        sub.advance(now);
        sub.active -= 1;
        drop(window);
        self.1.ended(self.0.name(), now);
    }
}

/// Per-frame committed `GPU_UPLOAD` (`card_mapped_buffer_inner`) request size
/// histogram for `XIAOHU_HITCH_EXPLAIN`.
///
/// Non-UAV foreground buckets:
/// - `0`: `<= 256 KiB` (`SCRATCH_FIRST`)
/// - `1`: `<= 1 MiB` (`SCRATCH_MIDDLE`)
/// - `2`: `<= 4 MiB` (`SCRATCH_CHUNK`)
/// - `3`: `<= 8 MiB` (stride/shift tables)
/// - `4`: `<= 16 MiB` (page directory)
/// - `5`: `<= 32 MiB` (card-mapped staging arenas)
/// - `6`: `> 32 MiB` (oversized one-shots)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CardMapSizes {
    fg_buckets: [u64; 7],
    fg_uav: u64,
    bg_count: u64,
    fg_total_bytes: u64,
    fg_max_bytes: u64,
}

impl CardMapSizes {
    const fn new() -> Self {
        Self {
            fg_buckets: [0; 7],
            fg_uav: 0,
            bg_count: 0,
            fg_total_bytes: 0,
            fg_max_bytes: 0,
        }
    }

    fn bucket_of(size: u64) -> usize {
        if size <= (256 << 10) {
            0
        } else if size <= (1 << 20) {
            1
        } else if size <= (4 << 20) {
            2
        } else if size <= (8 << 20) {
            3
        } else if size <= (16 << 20) {
            4
        } else if size <= (32 << 20) {
            5
        } else {
            6
        }
    }

    fn record(&mut self, size: u64, uav: bool, bg: bool) {
        if bg {
            self.bg_count = self.bg_count.saturating_add(1);
            return;
        }
        if uav {
            self.fg_uav = self.fg_uav.saturating_add(1);
        } else {
            let b = Self::bucket_of(size);
            self.fg_buckets[b] = self.fg_buckets[b].saturating_add(1);
        }
        self.fg_total_bytes = self.fg_total_bytes.saturating_add(size);
        if size > self.fg_max_bytes {
            self.fg_max_bytes = size;
        }
    }

    fn any(self) -> bool {
        self.fg_uav > 0 || self.bg_count > 0 || self.fg_buckets.iter().any(|&c| c > 0)
    }
}

struct Window {
    since: Option<Instant>,
    totals: [Total; KINDS],
    alloc_totals: [Total; ALLOC_KINDS],
    alloc_lanes: [Total; 2],
    file_sources: [Total; FILE_READ_SOURCES],
    file_calls: [u64; FILE_READ_SOURCES],
    file_max_ns: u64,
    paging_subs: [Total; PAGING_SUBS],
    cardmap_sizes: CardMapSizes,
}

struct Sample {
    elapsed: Duration,
    us: [u64; KINDS],
    alloc_us: [u64; ALLOC_KINDS],
    alloc_lanes: [u64; 2],
    file_source_us: [u64; FILE_READ_SOURCES],
    file_calls: [u64; FILE_READ_SOURCES],
    file_max_us: u64,
    paging_us: [u64; PAGING_SUBS],
    cardmap_sizes: CardMapSizes,
}

impl Window {
    const fn new() -> Self {
        Self {
            since: None,
            totals: [const { Total::new() }; KINDS],
            alloc_totals: [const { Total::new() }; ALLOC_KINDS],
            alloc_lanes: [const { Total::new() }; 2],
            file_sources: [const { Total::new() }; FILE_READ_SOURCES],
            file_calls: [0; FILE_READ_SOURCES],
            file_max_ns: 0,
            paging_subs: [const { Total::new() }; PAGING_SUBS],
            cardmap_sizes: CardMapSizes::new(),
        }
    }

    fn finish(&mut self, now: Instant, threshold: Duration) -> Option<Sample> {
        let elapsed = self.since.replace(now).map(|last| now - last);
        let us = self.totals.each_mut().map(|total| {
            total.advance(now);
            std::mem::take(&mut total.ns) / 1000
        });
        let alloc_us = self.alloc_totals.each_mut().map(|total| {
            total.advance(now);
            std::mem::take(&mut total.ns) / 1000
        });
        let alloc_lanes = self.alloc_lanes.each_mut().map(|total| {
            total.advance(now);
            std::mem::take(&mut total.ns) / 1000
        });
        let file_source_us = self.file_sources.each_mut().map(|total| {
            total.advance(now);
            std::mem::take(&mut total.ns) / 1000
        });
        let file_calls = std::mem::take(&mut self.file_calls);
        let file_max_us = std::mem::take(&mut self.file_max_ns) / 1000;
        let paging_us = self.paging_subs.each_mut().map(|total| {
            total.advance(now);
            std::mem::take(&mut total.ns) / 1000
        });
        let cardmap_sizes = std::mem::take(&mut self.cardmap_sizes);
        elapsed
            .filter(|dt| *dt > threshold)
            .map(|elapsed| Sample {
                elapsed,
                us,
                alloc_us,
                alloc_lanes,
                file_source_us,
                file_calls,
                file_max_us,
                paging_us,
                cardmap_sizes,
            })
    }
}

// This lock protects timestamps and counters only. File, driver and logging
// calls all run outside it.
static WINDOW: Mutex<Window> = Mutex::new(Window::new());

impl Kind {
    #[inline]
    pub(crate) fn enter(self) -> Option<Guard> {
        self.enter_with_file_source(None)
    }

    #[inline]
    fn enter_with_file_source(self, source: Option<FileReadSource>) -> Option<Guard> {
        if !ENABLED.load(Ordering::Relaxed) {
            return None;
        }
        let now = Instant::now();
        let mut window = WINDOW.lock().unwrap();
        let total = &mut window.totals[self as usize];
        total.advance(now);
        total.active += 1;
        if let Some(src) = source {
            let idx = src as usize;
            let src_total = &mut window.file_sources[idx];
            src_total.advance(now);
            src_total.active += 1;
            window.file_calls[idx] = window.file_calls[idx].saturating_add(1);
        }
        Some(Guard {
            kind: self,
            file_source: source,
            started: source.map(|_| now),
        })
    }
}

pub(crate) struct Guard {
    kind: Kind,
    file_source: Option<FileReadSource>,
    started: Option<Instant>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        let now = Instant::now();
        let mut window = WINDOW.lock().unwrap();
        let total = &mut window.totals[self.kind as usize];
        total.advance(now);
        total.active -= 1;
        if let Some(src) = self.file_source {
            let src_total = &mut window.file_sources[src as usize];
            src_total.advance(now);
            src_total.active -= 1;
            if let Some(started) = self.started {
                let ns = now.saturating_duration_since(started).as_nanos().min(u64::MAX as u128) as u64;
                if ns > window.file_max_ns {
                    window.file_max_ns = ns;
                }
            }
        }
    }
}

pub(crate) struct AllocGuard {
    kind: AllocKind,
    lane: usize,
    began: CallBegan,
}

impl Drop for AllocGuard {
    fn drop(&mut self) {
        let now = Instant::now();
        let mut window = WINDOW.lock().unwrap();
        let all = &mut window.totals[Kind::Allocation as usize];
        all.advance(now);
        all.active -= 1;
        let sub = &mut window.alloc_totals[self.kind as usize];
        sub.advance(now);
        sub.active -= 1;
        let lane = &mut window.alloc_lanes[self.lane];
        lane.advance(now);
        lane.active -= 1;
        drop(window);
        self.began.ended(self.kind.name(), now);
    }
}

/// Enters `Kind::Allocation` with fine-grained site and foreground/background
/// attribution for `XIAOHU_HITCH_EXPLAIN`.
#[inline]
#[must_use]
pub(crate) fn alloc(kind: AllocKind) -> Option<AllocGuard> {
    if !ENABLED.load(Ordering::Relaxed) {
        return None;
    }
    let lane = usize::from(in_bg_alloc());
    let now = Instant::now();
    let mut window = WINDOW.lock().unwrap();
    let all = &mut window.totals[Kind::Allocation as usize];
    all.advance(now);
    all.active += 1;
    let sub = &mut window.alloc_totals[kind as usize];
    sub.advance(now);
    sub.active += 1;
    let l = &mut window.alloc_lanes[lane];
    l.advance(now);
    l.active += 1;
    Some(AllocGuard { kind, lane, began: CallBegan::now(now) })
}

/// Records the requested size and UAV flag of a synchronous committed
/// `GPU_UPLOAD` (`card_mapped_buffer_inner`) allocation for `XIAOHU_HITCH_EXPLAIN`.
/// No-op (one relaxed atomic load) when `XIAOHU_HITCH_EXPLAIN` is off.
#[inline]
pub(crate) fn note_cardmap_commit(size: u64, uav: bool) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let bg = in_bg_alloc();
    let mut window = WINDOW.lock().unwrap();
    window.cardmap_sizes.record(size, uav, bg);
}

/// Keep the returned guard across the host-side file read.
#[inline]
#[must_use]
pub fn file_read() -> impl Sized {
    Kind::FileRead.enter()
}

/// Keep the returned guard across a host-side file read attributed to `source`.
#[inline]
#[must_use]
pub fn file_read_of(source: FileReadSource) -> impl Sized {
    Kind::FileRead.enter_with_file_source(Some(source))
}

/// Keep the returned guard across a blocking title fence wait.
#[inline]
#[must_use]
pub fn fence_wait() -> impl Sized {
    Kind::FenceWait.enter()
}

/// Keep the returned guard across a host WASAPI / spatial audio endpoint or stream call.
#[inline]
#[must_use]
pub fn audio() -> impl Sized {
    Kind::Audio.enter()
}

pub(crate) fn present(frame: u64) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let now = Instant::now();
    let threshold = Duration::from_millis(THRESHOLD_MS.load(Ordering::Relaxed));
    let sample = {
        let mut window = WINDOW.lock().unwrap();
        // (Not a frame that waited because the window is minimized.)
        window.finish(now, threshold).filter(|_| !crate::minimised::slowed())
    };
    let detail = crate::pipeline::hitch_detail::finish(now);
    let hitch_len = sample.as_ref().map(|s| s.elapsed);
    if let Some(Sample {
        elapsed,
        us: [
            heap_pass_us,
            pipeline_us,
            allocation_us,
            paging_api_us,
            file_read_us,
            thin_settle_us,
            dxgi_present_us,
            fence_wait_us,
            relay_wait_us,
            submit_us,
            reflex_us,
            cmd_alloc_us,
            audio_us,
        ],
        alloc_us: [
            tex_us,
            heap_grow_us,
            buf_place_us,
            tex_obj_us,
            buf_shared_us,
            buf_cardmap_us,
            buf_uav_us,
            buf_owned_us,
        ],
        alloc_lanes: [fg_us, bg_us],
        file_source_us: [readfile_us, fread_us, dstorage_us, store_us],
        file_calls: [readfile_n, fread_n, dstorage_n, store_n],
        file_max_us,
        paging_us: [
            commit_us,
            decommit_us,
            decommit_bg_us,
            priority_us,
            priority_bg_us,
            tiles_us,
            budget_us,
            budget_bg_us,
        ],
        cardmap_sizes,
    }) = sample
    {
        let buf_commit_us = buf_shared_us
            .saturating_add(buf_cardmap_us)
            .saturating_add(buf_uav_us)
            .saturating_add(buf_owned_us);
        tracing::info!(
            frame,
            frame_us = elapsed.as_micros() as u64,
            heap_pass_us,
            pipeline_us,
            allocation_us,
            paging_api_us,
            file_read_us,
            thin_settle_us,
            dxgi_present_us,
            fence_wait_us,
            relay_wait_us,
            submit_us,
            reflex_us,
            cmd_alloc_us,
            audio_us,
            "hitch explainer: title present interval, overlapping host thread-microseconds"
        );
        if allocation_us > 0 {
            let shared_on = crate::heaps::shared_buf_pool_active();
            let off_frame_on = crate::perf_flags::alloc_off_frame();
            match (shared_on, off_frame_on) {
                (true, true) => {
                    let stats = crate::heaps::shared_pool_stats();
                    let bg = crate::alloc_bg::heap_grow_stats();
                    tracing::info!(
                        frame,
                        fg_us,
                        bg_us,
                        tex_us,
                        heap_grow_us,
                        buf_place_us,
                        tex_obj_us,
                        buf_commit_us,
                        buf_shared_us,
                        buf_cardmap_us,
                        buf_uav_us,
                        buf_owned_us,
                        shared_pool_hits = stats.hits,
                        shared_pool_fallbacks = stats.fallbacks,
                        shared_pool_largest_kb = stats.largest_request.div_ceil(1024),
                        bg_refills = bg.bg_refills,
                        maker_spare_hits = bg.maker_spare_hits,
                        fg_heap_grows = bg.fg_grows,
                        fg_last_kind = bg.fg_last_kind,
                        fg_last_kb = bg.fg_last_bytes.div_ceil(1024),
                        "hitch explainer alloc: allocation_us breakdown by lane and site"
                    );
                }
                (true, false) => {
                    let stats = crate::heaps::shared_pool_stats();
                    tracing::info!(
                        frame,
                        fg_us,
                        bg_us,
                        tex_us,
                        heap_grow_us,
                        buf_place_us,
                        tex_obj_us,
                        buf_commit_us,
                        buf_shared_us,
                        buf_cardmap_us,
                        buf_uav_us,
                        buf_owned_us,
                        shared_pool_hits = stats.hits,
                        shared_pool_fallbacks = stats.fallbacks,
                        shared_pool_largest_kb = stats.largest_request.div_ceil(1024),
                        "hitch explainer alloc: allocation_us breakdown by lane and site"
                    );
                }
                (false, true) => {
                    let bg = crate::alloc_bg::heap_grow_stats();
                    tracing::info!(
                        frame,
                        fg_us,
                        bg_us,
                        tex_us,
                        heap_grow_us,
                        buf_place_us,
                        tex_obj_us,
                        buf_commit_us,
                        buf_shared_us,
                        buf_cardmap_us,
                        buf_uav_us,
                        buf_owned_us,
                        bg_refills = bg.bg_refills,
                        maker_spare_hits = bg.maker_spare_hits,
                        fg_heap_grows = bg.fg_grows,
                        fg_last_kind = bg.fg_last_kind,
                        fg_last_kb = bg.fg_last_bytes.div_ceil(1024),
                        "hitch explainer alloc: allocation_us breakdown by lane and site"
                    );
                }
                (false, false) => {
                    tracing::info!(
                        frame,
                        fg_us,
                        bg_us,
                        tex_us,
                        heap_grow_us,
                        buf_place_us,
                        tex_obj_us,
                        buf_commit_us,
                        buf_shared_us,
                        buf_cardmap_us,
                        buf_uav_us,
                        buf_owned_us,
                        "hitch explainer alloc: allocation_us breakdown by lane and site"
                    );
                }
            }
        }
        if buf_cardmap_us > 0 && cardmap_sizes.any() {
            tracing::info!(
                frame,
                fg_256k = cardmap_sizes.fg_buckets[0],
                fg_1m = cardmap_sizes.fg_buckets[1],
                fg_4m = cardmap_sizes.fg_buckets[2],
                fg_8m = cardmap_sizes.fg_buckets[3],
                fg_16m = cardmap_sizes.fg_buckets[4],
                fg_32m = cardmap_sizes.fg_buckets[5],
                fg_gt32m = cardmap_sizes.fg_buckets[6],
                fg_uav = cardmap_sizes.fg_uav,
                bg_n = cardmap_sizes.bg_count,
                fg_total_kb = cardmap_sizes.fg_total_bytes.div_ceil(1024),
                fg_max_kb = cardmap_sizes.fg_max_bytes.div_ceil(1024),
                "hitch explainer cardmap: committed GPU_UPLOAD sizes"
            );
        }
        if file_read_us > 0 {
            tracing::info!(
                frame,
                readfile_us,
                readfile_n,
                fread_us,
                fread_n,
                dstorage_us,
                dstorage_n,
                store_us,
                store_n,
                file_max_us,
                "hitch explainer: file_read breakdown"
            );
        }
        if (commit_us
            | decommit_us
            | decommit_bg_us
            | priority_us
            | priority_bg_us
            | tiles_us
            | budget_us
            | budget_bg_us)
            != 0
        {
            tracing::info!(
                frame,
                commit_us,
                decommit_us,
                decommit_bg_us,
                priority_us,
                priority_bg_us,
                tiles_us,
                budget_us,
                budget_bg_us,
                "hitch explainer paging: overlapping host thread-microseconds by paging source"
            );
        }
        if pipeline_us > 0 || detail.any_nonzero() {
            tracing::info!(
                frame,
                frame_us = elapsed.as_micros() as u64,
                worker_pso_us = detail.worker_pso_us,
                frame_pso_us = detail.frame_pso_us,
                cold_compile_us = detail.cold_compile_us,
                draw_wait_us = detail.draw_wait_us,
                translate_us = detail.translate_us,
                first_mesh_bind_us = detail.first_mesh_bind_us,
                first_other_bind_us = detail.first_other_bind_us,
                "hitch explainer: pipeline breakdown"
            );
        }
    }
    crate::hitch_more::present(frame, now, hitch_len);
    crate::hitch_subphase::present(frame, now, hitch_len);
    crate::hitch_waits::present(frame, now, hitch_len);
    crate::hitch_maps::present(frame, hitch_len);
    crate::bind_watch::present(frame, hitch_len);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_between_file_calls_is_excluded() {
        let mut window = Window::new();
        let start = Instant::now();
        let cutoff = Duration::from_millis(DEFAULT_THRESHOLD_MS);
        assert!(window.finish(start, cutoff).is_none());
        let file = Kind::FileRead as usize;
        for (ms, active) in [(5, 1), (10, 0), (70, 1), (72, 0)] {
            window.totals[file].advance(start + Duration::from_millis(ms));
            window.totals[file].active = active;
        }
        let sample = window.finish(start + Duration::from_millis(100), cutoff).unwrap();
        assert_eq!(sample.us[file], 7_000);
    }

    #[test]
    fn hitch_window_splits_open_calls_and_excludes_exact_cutoff() {
        let mut window = Window::new();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let cutoff = Duration::from_millis(DEFAULT_THRESHOLD_MS);
        let file = Kind::FileRead as usize;
        assert!(window.finish(start, cutoff).is_none());
        window.totals[file].advance(at(23));
        window.totals[file].active = 2;
        assert!(window.finish(at(33), cutoff).is_none());
        window.totals[file].advance(at(43));
        window.totals[file].active = 1;
        let sample = window.finish(at(67), cutoff).unwrap();
        assert_eq!(sample.elapsed, Duration::from_millis(34));
        assert_eq!(sample.us[file], 44_000);
        assert_eq!(sample.us[Kind::HeapPass as usize], 0);
    }

    #[test]
    fn threshold_defaults_to_33_ms_and_clamps_override() {
        assert_eq!(parse_threshold_ms(None), 33);
        assert_eq!(parse_threshold_ms(Some("")), 33);
        assert_eq!(parse_threshold_ms(Some("bogus")), 33);
        assert_eq!(parse_threshold_ms(Some("0")), 1);
        assert_eq!(parse_threshold_ms(Some(" 50 ")), 50);
        assert_eq!(parse_threshold_ms(Some("99999")), 10_000);
    }

    #[test]
    fn file_read_breakdown_tracks_sources_and_resets_per_window() {
        let mut window = Window::new();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let cutoff = Duration::from_millis(DEFAULT_THRESHOLD_MS);
        assert!(window.finish(start, cutoff).is_none());
        let rf = FileReadSource::ReadFile as usize;
        let ds = FileReadSource::Dstorage as usize;
        window.file_sources[rf].advance(at(10));
        window.file_sources[rf].active = 1;
        window.file_calls[rf] += 1;
        window.file_sources[rf].advance(at(25));
        window.file_sources[rf].active = 0;
        window.file_max_ns = 15_000_000;

        window.file_sources[ds].advance(at(30));
        window.file_sources[ds].active = 2;
        window.file_calls[ds] += 2;
        window.file_sources[ds].advance(at(40));
        window.file_sources[ds].active = 0;

        let sample = window.finish(at(60), cutoff).unwrap();
        assert_eq!(sample.file_source_us[rf], 15_000);
        assert_eq!(sample.file_calls[rf], 1);
        assert_eq!(sample.file_source_us[ds], 20_000);
        assert_eq!(sample.file_calls[ds], 2);
        assert_eq!(sample.file_source_us[FileReadSource::Fread as usize], 0);
        assert_eq!(sample.file_source_us[FileReadSource::DstorageStore as usize], 0);
        assert_eq!(sample.file_max_us, 15_000);

        // Next window starts clean.
        let next = window.finish(at(120), cutoff).unwrap();
        assert_eq!(next.file_source_us, [0; FILE_READ_SOURCES]);
        assert_eq!(next.file_calls, [0; FILE_READ_SOURCES]);
        assert_eq!(next.file_max_us, 0);
    }

    #[test]
    fn alloc_breakdown_splits_foreground_and_background_sites() {
        let mut window = Window::new();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let cutoff = Duration::from_millis(DEFAULT_THRESHOLD_MS);
        assert!(window.finish(start, cutoff).is_none());
        let alloc_idx = Kind::Allocation as usize;
        let tex_idx = AllocKind::TexHeap as usize;
        let heap_idx = AllocKind::HeapGrow as usize;
        window.totals[alloc_idx].advance(at(10));
        window.totals[alloc_idx].active = 1;
        window.alloc_totals[tex_idx].advance(at(10));
        window.alloc_totals[tex_idx].active = 1;
        window.alloc_lanes[0].advance(at(10));
        window.alloc_lanes[0].active = 1;

        window.totals[alloc_idx].advance(at(20));
        window.totals[alloc_idx].active = 2;
        window.alloc_totals[heap_idx].advance(at(20));
        window.alloc_totals[heap_idx].active = 1;
        window.alloc_lanes[1].advance(at(20));
        window.alloc_lanes[1].active = 1;

        window.totals[alloc_idx].advance(at(35));
        window.totals[alloc_idx].active = 1;
        window.alloc_totals[tex_idx].advance(at(35));
        window.alloc_totals[tex_idx].active = 0;
        window.alloc_lanes[0].advance(at(35));
        window.alloc_lanes[0].active = 0;

        window.totals[alloc_idx].advance(at(50));
        window.totals[alloc_idx].active = 0;
        window.alloc_totals[heap_idx].advance(at(50));
        window.alloc_totals[heap_idx].active = 0;
        window.alloc_lanes[1].advance(at(50));
        window.alloc_lanes[1].active = 0;

        let sample = window.finish(at(60), cutoff).unwrap();
        assert_eq!(sample.us[alloc_idx], 55_000);
        assert_eq!(sample.alloc_us[tex_idx], 25_000);
        assert_eq!(sample.alloc_us[heap_idx], 30_000);
        assert_eq!(sample.alloc_lanes[0], 25_000);
        assert_eq!(sample.alloc_lanes[1], 30_000);
    }

    #[test]
    fn bg_alloc_scope_nests_safely() {
        assert!(!in_bg_alloc());
        {
            let _outer = bg_alloc_scope();
            assert!(in_bg_alloc());
            {
                let _inner = bg_alloc_scope();
                assert!(in_bg_alloc());
            }
            assert!(in_bg_alloc());
        }
        assert!(!in_bg_alloc());
    }

    #[test]
    fn paging_sub_counters_split_sources_without_inflating_paging_api_for_budget() {
        let mut window = Window::new();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let cutoff = Duration::from_millis(DEFAULT_THRESHOLD_MS);
        assert!(window.finish(start, cutoff).is_none());

        assert!(PagingSub::Commit.counts_in_paging_api());
        assert!(PagingSub::Decommit.counts_in_paging_api());
        assert!(PagingSub::DecommitBg.counts_in_paging_api());
        assert!(PagingSub::Priority.counts_in_paging_api());
        assert!(PagingSub::PriorityBg.counts_in_paging_api());
        assert!(PagingSub::Tiles.counts_in_paging_api());
        assert!(!PagingSub::Budget.counts_in_paging_api());
        assert!(!PagingSub::BudgetBg.counts_in_paging_api());

        let paging = Kind::Paging as usize;
        let decommit = PagingSub::Decommit as usize;
        let budget = PagingSub::Budget as usize;

        window.totals[paging].advance(at(10));
        window.totals[paging].active = 1;
        window.paging_subs[decommit].advance(at(10));
        window.paging_subs[decommit].active = 1;
        window.totals[paging].advance(at(22));
        window.totals[paging].active = 0;
        window.paging_subs[decommit].advance(at(22));
        window.paging_subs[decommit].active = 0;

        window.paging_subs[budget].advance(at(30));
        window.paging_subs[budget].active = 1;
        window.paging_subs[budget].advance(at(35));
        window.paging_subs[budget].active = 0;

        let sample = window.finish(at(60), cutoff).unwrap();
        assert_eq!(sample.us[paging], 12_000);
        assert_eq!(sample.paging_us[decommit], 12_000);
        assert_eq!(sample.paging_us[budget], 5_000);
    }

    #[test]
    fn hitch_window_accounts_fence_and_relay_wait_separately() {
        let mut window = Window::new();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let cutoff = Duration::from_millis(DEFAULT_THRESHOLD_MS);
        assert!(window.finish(start, cutoff).is_none());
        let fence = Kind::FenceWait as usize;
        let relay = Kind::RelayWait as usize;
        window.totals[fence].advance(at(10));
        window.totals[fence].active = 1;
        window.totals[relay].advance(at(20));
        window.totals[relay].active = 1;
        window.totals[relay].advance(at(35));
        window.totals[relay].active = 0;
        window.totals[fence].advance(at(55));
        window.totals[fence].active = 0;
        let sample = window.finish(at(60), cutoff).unwrap();
        assert_eq!(sample.us[fence], 45_000);
        assert_eq!(sample.us[relay], 15_000);
    }

    #[test]
    fn hitch_window_tracks_submit_reflex_cmdalloc_audio_and_bufcommit_subsites() {
        let mut window = Window::new();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let cutoff = Duration::from_millis(DEFAULT_THRESHOLD_MS);
        assert!(window.finish(start, cutoff).is_none());

        for (kind, t0, t1) in [
            (Kind::Submit, 0, 12),
            (Kind::ReflexSleep, 5, 11),
            (Kind::CmdAlloc, 12, 16),
            (Kind::Audio, 16, 26),
        ] {
            let idx = kind as usize;
            window.totals[idx].advance(at(t0));
            window.totals[idx].active = 1;
            window.totals[idx].advance(at(t1));
            window.totals[idx].active = 0;
        }
        for (alloc, t0, t1) in [
            (AllocKind::BufCommitShared, 0, 4),
            (AllocKind::BufCommitCardMap, 4, 9),
            (AllocKind::BufCommitUav, 9, 15),
            (AllocKind::BufCommitOwned, 15, 22),
        ] {
            let idx = alloc as usize;
            window.alloc_totals[idx].advance(at(t0));
            window.alloc_totals[idx].active = 1;
            window.alloc_totals[idx].advance(at(t1));
            window.alloc_totals[idx].active = 0;
        }

        let sample = window.finish(at(35), cutoff).unwrap();
        assert_eq!(sample.us[Kind::Submit as usize], 12_000);
        assert_eq!(sample.us[Kind::ReflexSleep as usize], 6_000);
        assert_eq!(sample.us[Kind::CmdAlloc as usize], 4_000);
        assert_eq!(sample.us[Kind::Audio as usize], 10_000);
        assert_eq!(sample.alloc_us[AllocKind::BufCommitShared as usize], 4_000);
        assert_eq!(sample.alloc_us[AllocKind::BufCommitCardMap as usize], 5_000);
        assert_eq!(sample.alloc_us[AllocKind::BufCommitUav as usize], 6_000);
        assert_eq!(sample.alloc_us[AllocKind::BufCommitOwned as usize], 7_000);

        let next = window.finish(at(70), cutoff).unwrap();
        assert_eq!(next.us[Kind::Submit as usize], 0);
        assert_eq!(next.us[Kind::Audio as usize], 0);
        assert_eq!(next.alloc_us[AllocKind::BufCommitUav as usize], 0);
    }

    #[test]
    fn hitch_window_tracks_and_resets_cardmap_size_buckets() {
        let mut window = Window::new();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let cutoff = Duration::from_millis(DEFAULT_THRESHOLD_MS);
        assert!(window.finish(start, cutoff).is_none());

        window.cardmap_sizes.record(256 << 10, false, false);
        window.cardmap_sizes.record(1 << 20, false, false);
        window.cardmap_sizes.record(4 << 20, false, false);
        window.cardmap_sizes.record(8 << 20, false, false);
        window.cardmap_sizes.record(16 << 20, false, false);
        window.cardmap_sizes.record(32 << 20, false, false);
        window.cardmap_sizes.record(64 << 20, false, false);
        window.cardmap_sizes.record(2 << 20, true, false);
        window.cardmap_sizes.record(4 << 20, false, true);

        let sample = window.finish(at(40), cutoff).unwrap();
        assert_eq!(sample.cardmap_sizes.fg_buckets, [1, 1, 1, 1, 1, 1, 1]);
        assert_eq!(sample.cardmap_sizes.fg_uav, 1);
        assert_eq!(sample.cardmap_sizes.bg_count, 1);
        assert_eq!(sample.cardmap_sizes.fg_max_bytes, 64 << 20);
        assert!(sample.cardmap_sizes.any());

        let next = window.finish(at(80), cutoff).unwrap();
        assert!(!next.cardmap_sizes.any());
        assert_eq!(next.cardmap_sizes.fg_total_bytes, 0);
    }
}
