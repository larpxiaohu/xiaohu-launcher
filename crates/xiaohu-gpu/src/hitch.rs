//! Host thread-time overlapping each interval between title presents.
//! A frame boundary splits open calls, including calls on background workers.
use std::cell::Cell;
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use crate::slowtrace::Total;

static ENABLED: AtomicBool = AtomicBool::new(false);

#[inline]
pub(crate) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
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
fn in_bg_alloc() -> bool {
    BG_ALLOC_DEPTH.with(|d| d.get() > 0)
}

#[derive(Clone, Copy)]
pub(crate) enum AllocKind {
    TexHeap,
    HeapGrow,
    BufPlace,
    TexObj,
    BufCommit,
}

const ALLOC_KINDS: usize = AllocKind::BufCommit as usize + 1;
pub(crate) fn init() {
    static FLAG: OnceLock<bool> = OnceLock::new();
    ENABLED.store(
        crate::perf_flags::env_bool_default_off(
            &FLAG,
            "XIAOHU_HITCH_EXPLAIN",
            "explain title frames over 50 ms",
        ),
        Ordering::Relaxed,
    );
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
}

const KINDS: usize = Kind::RelayWait as usize + 1;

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
        Some(PagingGuard(self))
    }
}

pub(crate) struct PagingGuard(PagingSub);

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
        }
    }

    fn finish(&mut self, now: Instant) -> Option<Sample> {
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
        elapsed
            .filter(|dt| *dt > Duration::from_millis(50))
            .map(|elapsed| Sample {
                elapsed,
                us,
                alloc_us,
                alloc_lanes,
                file_source_us,
                file_calls,
                file_max_us,
                paging_us,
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
    Some(AllocGuard { kind, lane })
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

pub(crate) fn present(frame: u64) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let now = Instant::now();
    let sample = {
        let mut window = WINDOW.lock().unwrap();
        window.finish(now)
    };
    let detail = crate::pipeline::hitch_detail::finish(now);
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
        ],
        alloc_us: [tex_us, heap_grow_us, buf_place_us, tex_obj_us, buf_commit_us],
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
    }) = sample
    {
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
            "hitch explainer: title present interval, overlapping host thread-microseconds"
        );
        if allocation_us > 0 {
            tracing::info!(
                frame,
                fg_us,
                bg_us,
                tex_us,
                heap_grow_us,
                buf_place_us,
                tex_obj_us,
                buf_commit_us,
                "hitch explainer alloc: allocation_us breakdown by lane and site"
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
                "hitch explainer: pipeline breakdown"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_between_file_calls_is_excluded() {
        let mut window = Window::new();
        let start = Instant::now();
        assert!(window.finish(start).is_none());
        let file = Kind::FileRead as usize;
        for (ms, active) in [(5, 1), (10, 0), (70, 1), (72, 0)] {
            window.totals[file].advance(start + Duration::from_millis(ms));
            window.totals[file].active = active;
        }
        let sample = window.finish(start + Duration::from_millis(100)).unwrap();
        assert_eq!(sample.us[file], 7_000);
    }

    #[test]
    fn hitch_window_splits_open_calls_and_excludes_exactly_50_ms() {
        let mut window = Window::new();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let file = Kind::FileRead as usize;
        assert!(window.finish(start).is_none());
        window.totals[file].advance(at(40));
        window.totals[file].active = 2;
        assert!(window.finish(at(50)).is_none());
        window.totals[file].advance(at(60));
        window.totals[file].active = 1;
        let sample = window.finish(at(101)).unwrap();
        assert_eq!(sample.elapsed, Duration::from_millis(51));
        assert_eq!(sample.us[file], 61_000);
        assert_eq!(sample.us[Kind::HeapPass as usize], 0);
    }

    #[test]
    fn file_read_breakdown_tracks_sources_and_resets_per_window() {
        let mut window = Window::new();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        assert!(window.finish(start).is_none());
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

        let sample = window.finish(at(60)).unwrap();
        assert_eq!(sample.file_source_us[rf], 15_000);
        assert_eq!(sample.file_calls[rf], 1);
        assert_eq!(sample.file_source_us[ds], 20_000);
        assert_eq!(sample.file_calls[ds], 2);
        assert_eq!(sample.file_source_us[FileReadSource::Fread as usize], 0);
        assert_eq!(sample.file_source_us[FileReadSource::DstorageStore as usize], 0);
        assert_eq!(sample.file_max_us, 15_000);

        // Next window starts clean.
        let next = window.finish(at(120)).unwrap();
        assert_eq!(next.file_source_us, [0; FILE_READ_SOURCES]);
        assert_eq!(next.file_calls, [0; FILE_READ_SOURCES]);
        assert_eq!(next.file_max_us, 0);
    }

    #[test]
    fn alloc_breakdown_splits_foreground_and_background_sites() {
        let mut window = Window::new();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        assert!(window.finish(start).is_none());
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

        let sample = window.finish(at(60)).unwrap();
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
        assert!(window.finish(start).is_none());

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

        let sample = window.finish(at(60)).unwrap();
        assert_eq!(sample.us[paging], 12_000);
        assert_eq!(sample.paging_us[decommit], 12_000);
        assert_eq!(sample.paging_us[budget], 5_000);
    }

    #[test]
    fn hitch_window_accounts_fence_and_relay_wait_separately() {
        let mut window = Window::new();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        assert!(window.finish(start).is_none());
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
        let sample = window.finish(at(60)).unwrap();
        assert_eq!(sample.us[fence], 45_000);
        assert_eq!(sample.us[relay], 15_000);
    }
}
