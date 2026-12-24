//! Fine-grained pipeline sub-breakdown for `XIAOHU_HITCH_EXPLAIN=1`.
//!
//! Splits overlapping pipeline host time within each title present interval into:
//! - `worker_pso_us`: `Create*PipelineState` on a background/urgent pipeline worker
//! - `frame_pso_us`: `Create*PipelineState` on a non-worker (title/frame) thread
//! - `cold_compile_us`: `Create*PipelineState(None)` (driver cache miss: absent/damaged/refused blob)
//! - `draw_wait_us`: title thread waiting for a pipeline in `wait_for`/`wait`/`wait_lasting`/`wait_budgeted`
//! - `translate_us`: cold shader translation (`pipeline::timed` on `OnceLock` miss)
//! - `first_mesh_bind_us`: first real `SetPipelineState` of a mesh pipeline on a recording thread
//! - `first_other_bind_us`: the same of a compute pipeline or one with a vertex shader
//!
//! Inactive when `XIAOHU_HITCH_EXPLAIN` is off (single relaxed atomic check).
use std::sync::Mutex;
use std::time::Instant;

use crate::slowtrace::Total;

#[derive(Clone, Copy)]
enum SubKind {
    WorkerPso = 0,
    FramePso = 1,
    ColdCompile = 2,
    DrawWait = 3,
    Translate = 4,
    FirstMeshBind = 5,
    FirstOtherBind = 6,
}

const SUB_KINDS: usize = SubKind::FirstOtherBind as usize + 1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Breakdown {
    pub(crate) worker_pso_us: u64,
    pub(crate) frame_pso_us: u64,
    pub(crate) cold_compile_us: u64,
    pub(crate) draw_wait_us: u64,
    pub(crate) translate_us: u64,
    pub(crate) first_mesh_bind_us: u64,
    pub(crate) first_other_bind_us: u64,
}

impl Breakdown {
    #[inline]
    pub(crate) fn any_nonzero(self) -> bool {
        (self.worker_pso_us
            | self.frame_pso_us
            | self.cold_compile_us
            | self.draw_wait_us
            | self.translate_us
            | self.first_mesh_bind_us
            | self.first_other_bind_us)
            != 0
    }
}

struct DetailWindow {
    totals: [Total; SUB_KINDS],
}

impl DetailWindow {
    const fn new() -> Self {
        Self {
            totals: [const { Total::new() }; SUB_KINDS],
        }
    }

    fn enter(&mut self, kind: SubKind, now: Instant) {
        let total = &mut self.totals[kind as usize];
        total.advance(now);
        total.active += 1;
    }

    fn leave(&mut self, kind: SubKind, now: Instant) {
        let total = &mut self.totals[kind as usize];
        total.advance(now);
        total.active = total.active.saturating_sub(1);
    }

    fn finish(&mut self, now: Instant) -> Breakdown {
        let us = self.totals.each_mut().map(|total| {
            total.advance(now);
            std::mem::take(&mut total.ns) / 1000
        });
        Breakdown {
            worker_pso_us: us[SubKind::WorkerPso as usize],
            frame_pso_us: us[SubKind::FramePso as usize],
            cold_compile_us: us[SubKind::ColdCompile as usize],
            draw_wait_us: us[SubKind::DrawWait as usize],
            translate_us: us[SubKind::Translate as usize],
            first_mesh_bind_us: us[SubKind::FirstMeshBind as usize],
            first_other_bind_us: us[SubKind::FirstOtherBind as usize],
        }
    }
}

// Protects timestamps and active counts only; never held across driver/file/log calls.
static DETAIL: Mutex<DetailWindow> = Mutex::new(DetailWindow::new());

pub(crate) struct SubGuard {
    primary: SubKind,
    secondary: Option<SubKind>,
    started: Instant,
}

impl Drop for SubGuard {
    fn drop(&mut self) {
        let now = Instant::now();
        let mut w = DETAIL.lock().unwrap_or_else(|e| e.into_inner());
        w.leave(self.primary, now);
        if let Some(sec) = self.secondary {
            w.leave(sec, now);
        }
        drop(w);
        // A title thread waited for a pipeline or made one itself: flagged
        // when near a hitch frame (`crate::hitch_more`).
        if matches!(self.primary, SubKind::DrawWait | SubKind::FramePso) {
            crate::hitch_more::event_since(crate::hitch_more::Event::PipelineWait, self.started);
        }
    }
}

#[inline]
fn enter_pair(primary: SubKind, secondary: Option<SubKind>) -> Option<SubGuard> {
    if !crate::hitch::enabled() {
        return None;
    }
    let now = Instant::now();
    let mut w = DETAIL.lock().unwrap_or_else(|e| e.into_inner());
    w.enter(primary, now);
    if let Some(sec) = secondary {
        w.enter(sec, now);
    }
    Some(SubGuard { primary, secondary, started: now })
}

#[inline]
pub(crate) fn enter_pso(on_worker: bool, cold_compile: bool) -> Option<SubGuard> {
    let primary = if on_worker {
        SubKind::WorkerPso
    } else {
        SubKind::FramePso
    };
    let secondary = cold_compile.then_some(SubKind::ColdCompile);
    enter_pair(primary, secondary)
}

#[inline]
pub(crate) fn enter_draw_wait() -> Option<SubGuard> {
    enter_pair(SubKind::DrawWait, None)
}

#[inline]
pub(crate) fn enter_translate() -> Option<SubGuard> {
    enter_pair(SubKind::Translate, None)
}

#[inline]
pub(crate) fn enter_first_bind(mesh: bool) -> Option<SubGuard> {
    enter_pair(if mesh { SubKind::FirstMeshBind } else { SubKind::FirstOtherBind }, None)
}

pub(crate) fn finish(now: Instant) -> Breakdown {
    let mut w = DETAIL.lock().unwrap_or_else(|e| e.into_inner());
    w.finish(now)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn pipeline_ahead_hitch_detail_splits_sub_kinds_across_present() {
        let mut w = DetailWindow::new();
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);

        // First frame: worker PSO + cold compile open across present boundary at 50 ms.
        w.enter(SubKind::WorkerPso, at(10));
        w.enter(SubKind::ColdCompile, at(10));
        w.enter(SubKind::Translate, at(20));
        w.leave(SubKind::Translate, at(35));
        let b1 = w.finish(at(50));
        assert_eq!(b1.worker_pso_us, 40_000);
        assert_eq!(b1.cold_compile_us, 40_000);
        assert_eq!(b1.translate_us, 15_000);
        assert_eq!(b1.frame_pso_us, 0);
        assert_eq!(b1.draw_wait_us, 0);
        assert!(b1.any_nonzero());

        // Second frame: open worker PSO ends at 70 ms, frame draw wait runs 60..90 ms,
        // inline frame PSO runs 65..85 ms.
        w.enter(SubKind::DrawWait, at(60));
        w.enter(SubKind::FramePso, at(65));
        w.leave(SubKind::WorkerPso, at(70));
        w.leave(SubKind::ColdCompile, at(70));
        w.leave(SubKind::FramePso, at(85));
        w.leave(SubKind::DrawWait, at(90));
        let b2 = w.finish(at(100));
        assert_eq!(b2.worker_pso_us, 20_000);
        assert_eq!(b2.cold_compile_us, 20_000);
        assert_eq!(b2.frame_pso_us, 20_000);
        assert_eq!(b2.draw_wait_us, 30_000);
        assert_eq!(b2.translate_us, 0);

        // Idle frame reports all zeroes.
        let b3 = w.finish(at(160));
        assert!(!b3.any_nonzero());
    }

    #[test]
    fn first_mesh_bind_hitch_detail_tracks_across_present() {
        let mut w = DetailWindow::new();
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);

        w.enter(SubKind::FirstMeshBind, at(12));
        w.leave(SubKind::FirstMeshBind, at(29));
        w.enter(SubKind::FirstOtherBind, at(30));
        w.leave(SubKind::FirstOtherBind, at(34));
        let b1 = w.finish(at(50));
        assert_eq!(b1.first_mesh_bind_us, 17_000);
        assert_eq!(b1.first_other_bind_us, 4_000);
        assert_eq!(b1.worker_pso_us, 0);
        assert_eq!(b1.frame_pso_us, 0);
        assert!(b1.any_nonzero());

        let b2 = w.finish(at(80));
        assert_eq!(b2.first_mesh_bind_us, 0);
        assert_eq!(b2.first_other_bind_us, 0);
        assert!(!b2.any_nonzero());
    }
}
