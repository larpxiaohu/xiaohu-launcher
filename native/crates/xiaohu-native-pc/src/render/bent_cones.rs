//! Clean native compute stand-in for `CS_ScreenSpaceBentConesCheckerboard` (`117143a278e9a631`)
//! (`XIAOHU_NATIVE_FAST_BENT_CONES=1`, `bent_cones_fast` among the parts that take turns; off until measured).
//!
//! `CS_ScreenSpaceBentConesCheckerboard` runs EVERY frame (both active and rested) for `0.190 ms` at 2560x1440
//! (`SM=70.9%`, `L1=39.2%`, `occcs=48.0%`). It cannot simply be skipped on rested `gather_rest` frames because its
//! primary output `u0` (`u1.7`, full-res bent normal + AO) is read every frame by all ~180 tiled-lighting
//! `PS_PBR_MATERIAL_*` pixel draws at `t0.134`. However, its secondary output `u1` (`u1.6`, 1/8-res disocclusion
//! confidence) is read ONLY by `CS_ScreenSpaceBentCones_DisocclusionDilate` (`3811b073`) and active
//! `CS_ScreenProbes_TemporalResolve` (`34fb51b8`) — zero live readers on rested RT frames.
//!
//! In `render.pack`, the translated DXIL (`117143a278e9a631.3.0.dxil`, 19,528 B, 2,010 lines of LLVM IR):
//! * executes 19 software 7-op GCN trig range reductions (133 ALU ops) instead of native `sincos()`;
//! * executes 22 non-fast IEEE `fdiv`s, 20+ legacy-mul zero checks, 4 dead LDS zero-stores at entry, duplicate
//!   `t128` raw loads (`off+56`, `off+68`), 4x 7-op `clamp(0..7)` chains, and 4x redundant `sqrt`+`rsqrt` pairs;
//! * runs 2 extra barriers and a 64-way LDS `atomicrmw add` just to reduce two 4x8 halves for `u1`.
//!
//! Our stand-in supplies two bit-exact variants:
//! * `117143a278e9a631.fast.dxil` (active / non-rested frames): `[WaveSize(32)] [numthreads(8,8,1)]`, native `sincos()`,
//!   fast `rcp()`, deduplicated raw loads, Wave32 `WaveActiveSum` replacing the 64-way LDS atomic + 1 barrier;
//! * `117143a278e9a631.rested.dxil` (rested RT frames when `gather_rest::rests() && light::rays()`): keeps `u0`
//!   bit-exact for tiled lighting while compiling out the entire unread `u1` disocclusion pass (`t4`, `t5` gather,
//!   `t7`, 2nd barrier, LDS reduction, `u1` store).
//!
//! Built via:
//! `dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -Fo 117143a278e9a631.fast.dxil 117143a278e9a631.fast.compute.hlsl`
//! `dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -Fo 117143a278e9a631.rested.dxil 117143a278e9a631.rested.compute.hlsl`
//! If empty, or if a pack binds different registers/constants, the pack's own program runs.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

use super::gather_rest;
use super::pipelines::Made;
use super::plan::{Plan, StagePlan};
use super::recorder::Recorder;
use super::stand_in::{StandIn, Wants};
use crate::engine::parts::{BENT_CONES_FAST, GATHER_REST_DEAD};

/// `CS_ScreenSpaceBentConesCheckerboard`.
pub(super) const BENT_CONES: u64 = 0x1171_43a2_78e9_a631;

pub(super) const PROGRAM_FAST: &[u8] = include_bytes!("../../shaders/programs/117143a278e9a631.fast.dxil");
pub(super) const PROGRAM_RESTED: &[u8] = include_bytes!("../../shaders/programs/117143a278e9a631.rested.dxil");

/// Exact registers of `117143a278e9a631.3.0.bind` (`render.pack`, USUAL).
const WANTS: Wants = Wants {
    constants: &[(1, 9), (1, 8), (0, 123)],
    raw: &[(1, 1)],
    read: &[(1, 5), (0, 94), (0, 48), (0, 56), (0, 65), (1, 2), (1, 3), (1, 4)],
    written: &[(1, 7), (1, 6)],
    shifts: 6,
    table_1: Some(5),
};

static FAST: StandIn = StandIn::new("screen-space bent cones", PROGRAM_FAST, WANTS);
static RESTED: StandIn = StandIn::new("screen-space bent cones (rested)", PROGRAM_RESTED, WANTS);

static OURS_FULL: AtomicU64 = AtomicU64::new(0);
static OURS_RESTED: AtomicU64 = AtomicU64::new(0);
static THEIRS: AtomicU64 = AtomicU64::new(0);

/// Which variant to bind on this dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Form {
    Full,
    Rested,
}

fn refuses(fast: &[u8], rested: &[u8]) -> Option<&'static str> {
    if fast.is_empty() || rested.is_empty() {
        Some("shaders/programs/117143a278e9a631.{fast,rested}.dxil were not both compiled")
    } else {
        None
    }
}

fn is_there() -> bool {
    static THERE: OnceLock<bool> = OnceLock::new();
    *THERE.get_or_init(|| {
        if !BENT_CONES_FAST.wanted() {
            return false;
        }
        let why = refuses(PROGRAM_FAST, PROGRAM_RESTED);
        match why {
            Some(why) => BENT_CONES_FAST.is_not(why),
            None => BENT_CONES_FAST.is_there("CS_ScreenSpaceBentConesCheckerboard runs our fast native stand-in (skipping unread u1 on rested RT frames)"),
        }
        why.is_none()
    })
}

/// Only skip `u1` (`Form::Rested`) when `gather_rest` rests with rays AND `GATHER_REST_DEAD` is on
/// (which guarantees `CS_ScreenSpaceBentCones_DisocclusionDilate` `3811b073` is also skipped, leaving 0 readers of `u1`).
fn choose_form(rests: bool, rays: bool, dead_skipped: bool) -> Form {
    if rests && rays && dead_skipped { Form::Rested } else { Form::Full }
}

/// Verifies `t128` (`(1, 1)`) carries `shift_index == 0` as hardcoded in `117143a278e9a631.fast.compute.hlsl`.
fn raw_shifts_ok(stage: &StagePlan) -> bool {
    stage.raw_srvs.iter().any(|r| (r.slot, r.entry, r.shift_index) == (1, 1, 0))
}

fn plan_ok(plan: &Plan) -> bool {
    plan.stages.first().is_some_and(raw_shifts_ok)
}

/// Which variant stands in for `hash`, if `bent_cones_fast` is active just now.
#[inline]
pub(super) fn of(hash: u64) -> Option<Form> {
    if hash != BENT_CONES || !is_there() {
        return None;
    }
    if super::card::is_nvidias() && BENT_CONES_FAST.works() {
        Some(choose_form(gather_rest::rests(), super::light::rays(), GATHER_REST_DEAD.on()))
    } else {
        THEIRS.fetch_add(1, Relaxed);
        None
    }
}

fn format_line(full: u64, rested: u64, theirs: u64) -> Option<String> {
    (full + rested + theirs > 0).then(|| {
        format!(
            "screen-space bent cones: {full} full + {rested} rested (u1 skipped) with our programs, {theirs} with the pack's (XIAOHU_NATIVE_FAST_BENT_CONES=0: always)"
        )
    })
}

/// Summary line for the periodic report (`render/hooks.rs`).
pub(super) fn line() -> Option<String> {
    format_line(OURS_FULL.swap(0, Relaxed), OURS_RESTED.swap(0, Relaxed), THEIRS.swap(0, Relaxed))
}

impl Recorder {
    /// Right before the dispatch: swaps in our stand-in for `CS_ScreenSpaceBentConesCheckerboard` (`117143a278e9a631`).
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], behind [`Recorder::arguments`] for the pipeline `made`.
    pub(super) unsafe fn bent_cones_by_hand(&mut self, list: &ID3D12GraphicsCommandList7, made: &Made, form: Form) {
        if !plan_ok(&made.plan) {
            THEIRS.fetch_add(1, Relaxed);
            return;
        }
        let stand_in = match form {
            Form::Full => &FAST,
            Form::Rested => &RESTED,
        };
        // SAFETY: `list` is open behind `Recorder::arguments` with `made`'s root signature set.
        if unsafe { stand_in.set(&self.shared().device, made, list) } {
            self.forget_pipeline();
            match form {
                Form::Full => OURS_FULL.fetch_add(1, Relaxed),
                Form::Rested => OURS_RESTED.fetch_add(1, Relaxed),
            };
        } else {
            THEIRS.fetch_add(1, Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_if_either_variant_is_empty() {
        assert_eq!(refuses(b"DXBC", b"DXBC"), None);
        assert!(refuses(b"", b"DXBC").is_some());
        assert!(refuses(b"DXBC", b"").is_some());
    }

    #[test]
    fn chooses_rested_only_when_gather_rests_with_rays_and_dead_skipped() {
        assert_eq!(choose_form(true, true, true), Form::Rested);
        assert_eq!(choose_form(true, true, false), Form::Full);
        assert_eq!(choose_form(true, false, true), Form::Full);
        assert_eq!(choose_form(false, true, true), Form::Full);
        assert_eq!(choose_form(false, false, false), Form::Full);
    }

    #[test]
    fn nothing_stands_in_when_unasked() {
        if std::env::var_os("XIAOHU_NATIVE_FAST_BENT_CONES").is_none() && std::env::var_os("XIAOHU_NATIVE_PC_PARTS").is_none() {
            assert_eq!(of(BENT_CONES), None);
        }
        assert_eq!(of(0x8cb2_7ccf_2d50_c606), None);
        assert_eq!(of(0), None);
    }

    #[test]
    fn format_line_reports_counts_and_omits_zero() {
        assert_eq!(format_line(0, 0, 0), None);
        let s = format_line(120, 120, 2).unwrap();
        assert!(s.contains("120 full + 120 rested") && s.contains("2 with the pack's"), "{s}");
    }

    #[test]
    fn embedded_programs_are_valid_dxbc_or_empty() {
        for code in [PROGRAM_FAST, PROGRAM_RESTED] {
            assert!(
                code.is_empty()
                    || (code.len() >= 28
                        && code.starts_with(b"DXBC")
                        && u32::from_le_bytes(code[24..28].try_into().unwrap()) as usize == code.len())
            );
        }
    }
}
