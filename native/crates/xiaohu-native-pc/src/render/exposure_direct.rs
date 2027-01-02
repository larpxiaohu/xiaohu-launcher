//! Skips the redundant full-resolution `CS_BloomDownsampleKaris` pass that feeds only `PS_LuminanceSourceDownsample`
//! (`XIAOHU_NATIVE_PC_EXPOSURE_DIRECT=1`; off by default, `engine::parts::EXPOSURE_DIRECT`).
//!
//! In phase 15 (`scene, post effects`), the engine runs:
//! 1. `CS_BloomDownsampleKaris` (`93cbd0fbe56c13e3`, ~0.073 ms at 2560x1440): 13-tap Karis downsample from the full-resolution
//!    post-DLSS scene (`t1.1`, e.g. `tex303`) into half-resolution scratch (`u1.2`, e.g. `tex390`).
//! 2. `PS_LuminanceSourceDownsample` (`f51f7e1be64e6e9e`): reads only `t1.0` (`tex390`) with normalized-UV `sampleLevel.f32`
//!    and a static bilinear clamp sampler (verified in `render.pack` `VSH5` + `DXIL`: no `getDimensions`, no `textureLoad`)
//!    to produce the small exposure source (`tex391` -> `tex392` -> 256-bin histogram).
//! 3. Ten dispatches later, `CS_BloomDownsampleKarisWithOpticalMask` (`84cab312955c0693`) overwrites the entire `tex390`
//!    from `tex303` again for bloom.
//!
//! After [`WARM_FRAMES`] consecutive frames confirm the exact `(src, dst)` pair and same-list ordering of all three passes,
//! this part skips pass 1 (`CS_BloomDownsampleKaris`) and substitutes `tex303`'s already-resolved SRV slot (`Layout::Home`)
//! into `PS_LuminanceSourceDownsample`'s `t1.0`. All barriers, bloom mips, and later `CS_BloomDownsampleKaris` dispatches
//! (after `WithOpticalMask`) stay untouched. Zero custom shaders, zero temporal lag, works on every GPU.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::engine::{Pipe, Roots};
use super::plan::Plan;
use super::recorder::Recorder;
use super::textures::Tex;
use crate::engine::parts::{EXPOSURE_DIRECT, POST_REST};

/// Phase 15 (`scene, post effects`).
const PHASE: u32 = 15;
/// `CS_BloomDownsampleKaris`.
const KARIS_DOWNSAMPLE: u64 = 0x93cb_d0fb_e56c_13e3;
/// `CS_BloomDownsampleKarisWithOpticalMask`: always runs, teaches `(src, dst)`, and marks the end of the exposure-only window.
const OPTICAL_MASK: u64 = 0x84ca_b312_955c_0693;
/// `PS_LuminanceSourceDownsample`.
pub(super) const LUMA_SOURCE: u64 = 0xf51f_7e1b_e64e_6e9e;
/// `CS_BloomDownsampleKarisWithOpticalMask`'s full-resolution scene SRV (`t1.1`).
const OPTICAL_MASK_SRC: (u8, u32) = (1, 1);
/// `PS_LuminanceSourceDownsample`'s single SRV (`t1.0`).
pub(super) const LUMA_SRV_SLOT: u8 = 1;
pub(super) const LUMA_SRV_ENTRY: u32 = 0;
/// Consecutive verified same-list frames required before skipping pass 1.
const WARM_FRAMES: u32 = 2;

/// Armed per-recorder redirect from a skipped pass-1 `CS_BloomDownsampleKaris` to the immediately following `PS_LuminanceSourceDownsample`.
pub(super) struct Pending {
    list: u64,
    dst_id: u32,
    src_slot: u32,
    src: Arc<Tex>,
}

/// Decision for a `CS_BloomDownsampleKaris` dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Karis {
    /// Post-`WithOpticalMask` bloom mip or unrelated target: never counted or touched.
    Ignore,
    /// Pre-`WithOpticalMask` exposure downsample that ran normally (warming up, held off, or blocked).
    Pass,
    /// Pre-`WithOpticalMask` exposure downsample verified safe to skip and redirect.
    Skip,
}

/// Pure ordering and pair-verification state machine (unit-tested without D3D12).
struct Watch {
    /// Confirmed `(full_res_src_id, half_res_dst_id)` pair (`tex303`, `tex390`).
    pair: Option<(u32, u32)>,
    /// Last frame on which `CS_BloomDownsampleKarisWithOpticalMask` ran.
    optical_frame: Option<u64>,
    /// Most recent pre-`WithOpticalMask` `CS_BloomDownsampleKaris`: `(frame, list_number, src_id, dst_id)`.
    karis_seen: Option<(u64, u64, u32, u32)>,
    /// Last frame on which `PS_LuminanceSourceDownsample` read `dst_id` in the same list as `karis_seen` (or was redirected).
    luma_matched_frame: Option<u64>,
    /// Consecutive frames where `Karis` -> same-list `LumaSource` -> `WithOpticalMask` confirmed `pair`.
    warm: u32,
}

impl Watch {
    const fn new() -> Watch {
        Watch { pair: None, optical_frame: None, karis_seen: None, luma_matched_frame: None, warm: 0 }
    }

    fn on_optical_mask(&mut self, frame: u64, src_id: u32, dst_id: u32, src_larger: bool) {
        self.optical_frame = Some(frame);
        if !src_larger || src_id == dst_id {
            self.pair = None;
            self.warm = 0;
            return;
        }
        let matched = self.luma_matched_frame.take().is_some_and(|lf| frame.saturating_sub(lf) <= 1);
        if self.pair == Some((src_id, dst_id)) {
            if matched {
                self.warm = self.warm.saturating_add(1);
            }
        } else {
            self.pair = Some((src_id, dst_id));
            self.warm = 0;
        }
    }

    fn on_karis(&mut self, frame: u64, list: u64, src_id: u32, dst_id: u32, src_larger: bool, allowed: bool) -> Karis {
        // After `WithOpticalMask` on `frame`, any `CS_BloomDownsampleKaris` is a downstream bloom mip.
        if self.optical_frame == Some(frame) || !src_larger || src_id == dst_id {
            return Karis::Ignore;
        }
        if let Some((_, want_dst)) = self.pair
            && dst_id != want_dst
        {
            return Karis::Ignore;
        }
        self.karis_seen = Some((frame, list, src_id, dst_id));
        if allowed && self.warm >= WARM_FRAMES && self.pair == Some((src_id, dst_id)) {
            Karis::Skip
        } else {
            Karis::Pass
        }
    }

    fn on_luma_source(&mut self, frame: u64, list: u64, tex_id: u32) {
        if let Some((kf, kl, _, kd)) = self.karis_seen
            && frame.saturating_sub(kf) <= 1
            && kl == list
            && kd == tex_id
        {
            self.luma_matched_frame = Some(frame);
        }
    }

    fn on_redirected(&mut self, frame: u64) {
        self.luma_matched_frame = Some(frame);
    }

    fn on_missed(&mut self) {
        self.warm = 0;
        self.luma_matched_frame = None;
        self.karis_seen = None;
    }
}

static WATCH: Mutex<Watch> = Mutex::new(Watch::new());
/// Periodic log counters since the last line: skipped pass-1 dispatches, redirected draws, missed redirects, passed-through pass-1 dispatches.
static SKIPPED: AtomicU64 = AtomicU64::new(0);
static REDIRECTED: AtomicU64 = AtomicU64::new(0);
static MISSED: AtomicU64 = AtomicU64::new(0);
static PASSED: AtomicU64 = AtomicU64::new(0);

fn watch() -> MutexGuard<'static, Watch> {
    WATCH.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether `exposure_direct` is asked for in this run (including while held off during `XIAOHU_NATIVE_PC_PARTS` turns so warm-up stays live).
#[inline]
pub(super) fn watches() -> bool {
    EXPOSURE_DIRECT.is_asked_for()
}

/// Called if a command list closes or resets with an unconsumed skipped pass-1 redirect.
pub(super) fn note_missed() {
    watch().on_missed();
    MISSED.fetch_add(1, Relaxed);
}

fn single_srv_place(plan: &Plan) -> Option<(u8, u32)> {
    let mut iter = plan.stages.iter().flat_map(|s| &s.srvs).flat_map(|run| &run.views).map(|(_, v)| (v.slot, v.entry));
    let first = iter.next()?;
    iter.next().is_none().then_some(first)
}

fn single_uav_place(plan: &Plan) -> Option<(u8, u32)> {
    let mut iter = plan.stages.iter().flat_map(|s| &s.uavs).flat_map(|run| &run.views).map(|(_, v)| (v.slot, v.entry));
    let first = iter.next()?;
    iter.next().is_none().then_some(first)
}

fn has_srv_place(plan: &Plan, want: (u8, u32)) -> bool {
    plan.stages.iter().flat_map(|s| &s.srvs).flat_map(|run| &run.views).any(|(_, v)| (v.slot, v.entry) == want)
}

impl Recorder {
    /// Observes `CS_BloomDownsampleKarisWithOpticalMask` and optionally skips the pre-optical-mask `CS_BloomDownsampleKaris`
    /// dispatch, arming `self.exposure_direct` for the immediately following `PS_LuminanceSourceDownsample` draw.
    ///
    /// # Safety
    /// As [`Recorder::picture_said`] and [`Recorder::slot_of_entry`], for a direct compute dispatch behind `arguments` and `tracker.emit_said`.
    pub(super) unsafe fn exposure_direct_compute(&mut self, pipe: Pipe, plan: &Plan) -> bool {
        if crate::engine::order::phase() != Some(PHASE) {
            return false;
        }
        let Some(cs) = self.hashes()[0] else { return false };
        if cs != OPTICAL_MASK && cs != KARIS_DOWNSAMPLE {
            return false;
        }
        let frame = self.shared().space.frames();

        if cs == OPTICAL_MASK {
            if !has_srv_place(plan, OPTICAL_MASK_SRC) {
                return false;
            }
            let Some(dst_place) = single_uav_place(plan) else { return false };
            // SAFETY: the caller's.
            let (Some(src), Some(dst)) = (unsafe { self.picture_said(pipe, OPTICAL_MASK_SRC) }, unsafe { self.picture_said(pipe, dst_place) }) else {
                return false;
            };
            let src_larger = src.title.width > dst.title.width && src.title.height > dst.title.height;
            watch().on_optical_mask(frame, src.id, dst.id, src_larger);
            return false;
        }

        let Some(src_place) = single_srv_place(plan) else { return false };
        let Some(dst_place) = single_uav_place(plan) else { return false };
        // SAFETY: the caller's.
        let (Some(src), Some(dst)) = (unsafe { self.picture_said(pipe, src_place) }, unsafe { self.picture_said(pipe, dst_place) }) else {
            return false;
        };
        let src_larger = src.title.width > dst.title.width && src.title.height > dst.title.height;
        let allowed = EXPOSURE_DIRECT.on() && !POST_REST.on() && !crate::script_watch::cutscene_plays();
        match watch().on_karis(frame, self.list_number(), src.id, dst.id, src_larger, allowed) {
            Karis::Ignore => false,
            Karis::Pass => {
                PASSED.fetch_add(1, Relaxed);
                false
            }
            Karis::Skip => {
                // SAFETY: the caller's; compute tables were brought up to date by `arguments`.
                let Some(src_slot) = (unsafe { self.slot_of_entry(pipe, src_place.0, src_place.1) }) else {
                    PASSED.fetch_add(1, Relaxed);
                    return false;
                };
                if self.exposure_direct.replace(Pending { list: self.list_number(), dst_id: dst.id, src_slot, src }).is_some() {
                    note_missed();
                }
                SKIPPED.fetch_add(1, Relaxed);
                true
            }
        }
    }

    /// Consumes an armed `exposure_direct` redirect for `PS_LuminanceSourceDownsample` (substituting the full-resolution scene SRV
    /// slot into `t1.0`), or records same-list pairing during warm-up / off-turns.
    ///
    /// # Safety
    /// As [`Recorder::picture_said`], called inside [`Recorder::arguments`] once graphics tables are up to date.
    pub(super) unsafe fn apply_exposure_direct(&mut self, roots: &Roots) {
        if crate::engine::order::phase() != Some(PHASE) {
            return;
        }
        let Some(table_i) = roots.table_at(LUMA_SRV_SLOT) else { return };
        // SAFETY: the caller's.
        let Some(tex) = (unsafe { self.picture_said(Pipe::Graphics, (LUMA_SRV_SLOT, LUMA_SRV_ENTRY)) }) else { return };
        let list = self.list_number();
        let frame = self.shared().space.frames();
        if let Some(pending) = self.exposure_direct.take() {
            if pending.list == list && pending.dst_id == tex.id {
                self.exposure_override = Some((table_i, pending.src_slot, pending.src));
                watch().on_redirected(frame);
                REDIRECTED.fetch_add(1, Relaxed);
                return;
            }
            note_missed();
        }
        watch().on_luma_source(frame, list, tex.id);
    }
}

/// For the periodic log report: since the last line.
pub(super) fn line() -> Option<String> {
    let [skipped, redirected, missed, passed] = [&SKIPPED, &REDIRECTED, &MISSED, &PASSED].map(|n| n.swap(0, Relaxed));
    said(skipped, redirected, missed, passed)
}

fn said(skipped: u64, redirected: u64, missed: u64, passed: u64) -> Option<String> {
    (skipped + redirected + missed + passed > 0).then(|| {
        format!(
            "the exposure's picture: {skipped} Karis downsamples left out ({redirected} read scene directly, {missed} missed, {passed} ran as ever) (XIAOHU_NATIVE_PC_EXPOSURE_DIRECT=0: always Karis)"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: u32 = 303;
    const DST: u32 = 390;
    const BLOOM_SRC: u32 = 409;
    const BLOOM_DST: u32 = 411;

    fn run_frame(w: &mut Watch, frame: u64, list: u64, allowed: bool) -> Karis {
        let decision = w.on_karis(frame, list, SRC, DST, true, allowed);
        if decision == Karis::Skip {
            w.on_redirected(frame);
        } else {
            w.on_luma_source(frame, list, DST);
        }
        w.on_optical_mask(frame, SRC, DST, true);
        // Downstream bloom mip after `WithOpticalMask` must always be ignored.
        assert_eq!(w.on_karis(frame, list, BLOOM_SRC, BLOOM_DST, true, allowed), Karis::Ignore);
        decision
    }

    #[test]
    fn warms_up_on_same_list_then_skips_only_pre_optical_mask_pass() {
        let mut w = Watch::new();
        // Frame 1 teaches `pair` on `WithOpticalMask`; frames 2 and 3 complete `WARM_FRAMES`.
        assert_eq!(run_frame(&mut w, 1, 100, true), Karis::Pass);
        assert_eq!(run_frame(&mut w, 2, 101, true), Karis::Pass);
        assert_eq!(run_frame(&mut w, 3, 102, true), Karis::Pass);
        assert_eq!(run_frame(&mut w, 4, 103, true), Karis::Skip);
        assert_eq!(run_frame(&mut w, 5, 104, true), Karis::Skip);
        // Held off during turns: passes through without losing warm-up, then skips immediately when back on.
        assert_eq!(run_frame(&mut w, 6, 105, false), Karis::Pass);
        assert_eq!(run_frame(&mut w, 7, 106, true), Karis::Skip);
    }

    #[test]
    fn split_list_never_warms_and_missed_redirect_resets_warmup() {
        let mut w = Watch::new();
        for frame in 1..=6 {
            assert_eq!(w.on_karis(frame, 100 + frame, SRC, DST, true, true), Karis::Pass);
            // `PS_LuminanceSourceDownsample` in a different list must not advance warm-up.
            w.on_luma_source(frame, 200 + frame, DST);
            w.on_optical_mask(frame, SRC, DST, true);
        }
        assert_eq!(w.warm, 0);
        // `pair` is already known from frames 1..=6 (`warm == 0`), so `WARM_FRAMES = 2` same-list frames (7 and 8) warm it and frame 9 skips
        // (same 2-frame warm-up checked after `on_missed` below; only a cold `pair == None` watch needs an extra frame to learn `pair`).
        for frame in 7..=8 {
            assert_eq!(run_frame(&mut w, frame, 300 + frame, true), Karis::Pass);
        }
        assert_eq!(run_frame(&mut w, 9, 309, true), Karis::Skip);
        w.on_missed();
        assert_eq!(run_frame(&mut w, 10, 310, true), Karis::Pass);
        assert_eq!(run_frame(&mut w, 11, 311, true), Karis::Pass);
        assert_eq!(run_frame(&mut w, 12, 312, true), Karis::Skip);
    }

    #[test]
    fn target_change_or_non_downscale_disables_skip_until_reverified() {
        let mut w = Watch::new();
        for frame in 1..=3 {
            assert_eq!(run_frame(&mut w, frame, 10 + frame, true), Karis::Pass);
        }
        assert_eq!(run_frame(&mut w, 4, 14, true), Karis::Skip);
        // Same-size or inverted texture sizes are ignored.
        assert_eq!(w.on_karis(5, 15, SRC, DST, false, true), Karis::Ignore);
        // Target swap on `WithOpticalMask` resets warm-up.
        w.on_optical_mask(5, SRC, 999, true);
        assert_eq!(w.warm, 0);
        assert_eq!(w.on_karis(6, 16, SRC, 999, true, true), Karis::Pass);
    }

    #[test]
    fn log_line_reports_counts_only_when_active() {
        assert_eq!(said(0, 0, 0, 0), None);
        let text = said(120, 120, 0, 60).unwrap();
        assert!(text.contains("120 Karis downsamples left out (120 read scene directly, 0 missed, 60 ran as ever)"));
        assert!(text.contains("XIAOHU_NATIVE_PC_EXPOSURE_DIRECT=0"));
    }
}
