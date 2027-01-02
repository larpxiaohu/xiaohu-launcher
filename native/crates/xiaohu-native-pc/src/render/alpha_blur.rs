//! Clean native compute stand-ins for the three heaviest `CS_AlphaTransmission*` passes in phase 14
//! (`XIAOHU_NATIVE_FAST_ALPHA_BLUR=1`, `alpha_blur_fast` among the parts that take turns; off until measured).
//!
//! In `phase 14 | cs | particles/alpha` (0.080 ms at 1488x832, 0.103 ms at DLSS Q, ~0.20 ms at 3440p),
//! three translated programs account for ~78% of the pass time (100 us of 129 us in the b90 trace):
//! * `CS_AlphTransmissionPrefilterMip` (`2da4beb386509b77`, 1x/frame): translated DXIL has 1,132 lines of
//!   LLVM IR, an LDS atomic wave-ID counter at startup, 44 wave shuffle ops, and 13 group barriers (including
//!   5 consecutive store-barrier-load-barrier pairs to pass 5 floats across two Wave32s). Our native
//!   `[16, 16, 1]` stand-in uses zero LDS atomics, zero wave ops, 64-way parallel mip-1 reduction, and 4
//!   ping-pong LDS barriers.
//! * `CS_AlphaTransmissionBlurGaussianX` (`3d002bca51069e01`, 5x/frame) and
//!   `CS_AlphaTransmissionBlurGaussianY` (`f753697c1c03772b`, 5x/frame): translated DXILs use 5 barriers,
//!   64-bit integer shifts indexing an unaligned `@code` weight table, and 44 fp16 pack/unpack conversions
//!   per pixel. Our native `[8, 8, 1]` stand-ins use clean fp32 LDS, 1 barrier, and compile-time weights
//!   decoded directly from the pack's `@code` table.
//!
//! Every pixel and every mip is computed with the exact same Karis-weighted Gaussian and depth-rejection
//! math (identical picture, zero refraction or disocclusion edge cases, works with ray tracing on or off).
//!
//! The `.dxil` files beside the sources are empty until compiled with `dxc` (`native/tools/h3-standins.ps1`);
//! while any is empty, or if a pack binds different registers/constants, the pack's own programs run.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

use super::pipelines::Made;
use super::plan::{Plan, Source, StagePlan, Words};
use super::recorder::Recorder;
use super::stand_in::{StandIn, Wants};
use crate::engine::parts::ALPHA_BLUR_FAST;

/// `CS_AlphTransmissionPrefilterMip`.
pub(super) const PREFILTER: u64 = 0x2da4_beb3_8650_9b77;
/// `CS_AlphaTransmissionBlurGaussianX`.
pub(super) const BLUR_X: u64 = 0x3d00_2bca_5106_9e01;
/// `CS_AlphaTransmissionBlurGaussianY`.
pub(super) const BLUR_Y: u64 = 0xf753_697c_1c03_772b;

pub(super) const PREFILTER_PROGRAM: &[u8] = include_bytes!("../../shaders/programs/2da4beb386509b77.fast.dxil");
pub(super) const BLUR_X_PROGRAM: &[u8] = include_bytes!("../../shaders/programs/3d002bca51069e01.fast.dxil");
pub(super) const BLUR_Y_PROGRAM: &[u8] = include_bytes!("../../shaders/programs/f753697c1c03772b.fast.dxil");

/// Exact registers of `2da4beb386509b77.3.0.bind` (`render.pack`, USUAL).
const PREFILTER_WANTS: Wants = Wants {
    constants: &[(1, 9)],
    raw: &[(0, 38)],
    read: &[(1, 0), (1, 1), (0, 159), (1, 2)],
    written: &[(1, 5), (1, 3), (1, 4), (1, 6), (1, 7), (1, 8)],
    shifts: 6,
    table_1: Some(5),
};

/// Exact registers of `3d002bca51069e01.3.0.bind` and `f753697c1c03772b.3.0.bind` (`render.pack`, USUAL).
const BLUR_WANTS: Wants = Wants {
    constants: &[(1, 3)],
    raw: &[(0, 38)],
    read: &[(1, 0), (1, 1), (0, 159)],
    written: &[(1, 2)],
    shifts: 7,
    table_1: Some(5),
};

static PREFILTER_FAST: StandIn = StandIn::new("alpha transmission prefilter mip", PREFILTER_PROGRAM, PREFILTER_WANTS);
static BLUR_X_FAST: StandIn = StandIn::new("alpha transmission blur X", BLUR_X_PROGRAM, BLUR_WANTS);
static BLUR_Y_FAST: StandIn = StandIn::new("alpha transmission blur Y", BLUR_Y_PROGRAM, BLUR_WANTS);

/// Which of the three phase-14 alpha transmission passes this dispatch is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Pass {
    Prefilter,
    BlurX,
    BlurY,
}

impl Pass {
    fn stand_in(self) -> &'static StandIn {
        match self {
            Pass::Prefilter => &PREFILTER_FAST,
            Pass::BlurX => &BLUR_X_FAST,
            Pass::BlurY => &BLUR_Y_FAST,
        }
    }
}

static PREFILTER_COUNT: AtomicU64 = AtomicU64::new(0);
static BLUR_X_COUNT: AtomicU64 = AtomicU64::new(0);
static BLUR_Y_COUNT: AtomicU64 = AtomicU64::new(0);
static THEIRS: AtomicU64 = AtomicU64::new(0);

fn known(hash: u64) -> Option<Pass> {
    match hash {
        PREFILTER => Some(Pass::Prefilter),
        BLUR_X => Some(Pass::BlurX),
        BLUR_Y => Some(Pass::BlurY),
        _ => None,
    }
}

fn refuses(prefilter: &[u8], blur_x: &[u8], blur_y: &[u8]) -> Option<&'static str> {
    if prefilter.is_empty() || blur_x.is_empty() || blur_y.is_empty() {
        Some("shaders/programs/{2da4beb386509b77,3d002bca51069e01,f753697c1c03772b}.fast.dxil were not all compiled")
    } else {
        None
    }
}

fn is_there() -> bool {
    static THERE: OnceLock<bool> = OnceLock::new();
    *THERE.get_or_init(|| {
        if !ALPHA_BLUR_FAST.wanted() {
            return false;
        }
        let why = refuses(PREFILTER_PROGRAM, BLUR_X_PROGRAM, BLUR_Y_PROGRAM);
        match why {
            Some(why) => ALPHA_BLUR_FAST.is_not(why),
            None => ALPHA_BLUR_FAST.is_there("CS_AlphaTransmission prefilter and Gaussian X/Y run our fast native stand-ins"),
        }
        why.is_none()
    })
}

/// Which of our stand-ins fits `hash`, if the part is on just now.
#[inline]
pub(super) fn of(hash: u64) -> Option<Pass> {
    let pass = known(hash)?;
    if !is_there() {
        return None;
    }
    if ALPHA_BLUR_FAST.works() {
        Some(pass)
    } else {
        THEIRS.fetch_add(1, Relaxed);
        None
    }
}

/// `BlurX` and `BlurY` also read `mip_index` from `ud[1].z` (`Constant { slot: 2, dword: 0 }` at word 6).
fn blur_words_ok(words: Option<&Words>) -> bool {
    words.is_some_and(|w| w.from.contains(&(6, Source::Constant { slot: 2, dword: 0 })))
}

/// Verifies the exact `RawShifts` 2-bit slots our HLSL stand-ins unpack: `exp_buf` (`t128, space1`) at
/// `shift_index == 0` (bits `0..1`) in all three passes, plus `mip_dims` (`t0, space2`) at `shift_index == 15`
/// (bits `30..31`) in `BlurX`/`BlurY`.
fn raw_shifts_ok(pass: Pass, stage: &StagePlan) -> bool {
    let exp_ok = stage.raw_srvs.first().is_some_and(|s| s.shift_index == 0);
    match pass {
        Pass::Prefilter => exp_ok,
        Pass::BlurX | Pass::BlurY => {
            let dims_ok = stage.srvs.iter().flat_map(|run| &run.views).next().is_some_and(|(_, v)| v.shift_index == 15);
            exp_ok && dims_ok
        }
    }
}

fn has_expected_words(pass: Pass, plan: &Plan) -> bool {
    let [stage] = &plan.stages[..] else { return false };
    if plan.heap_views.is_some() || plan.system.is_some() || !stage.halves.is_empty() {
        return false;
    }
    let packed = |runs: &[super::plan::Run]| {
        runs.iter().all(|run| run.count as usize == run.views.len() && run.views.iter().enumerate().all(|(i, (off, _))| *off == i as u32))
    };
    if !packed(&stage.srvs) || !packed(&stage.uavs) || !raw_shifts_ok(pass, stage) {
        return false;
    }
    match pass {
        Pass::Prefilter => true,
        Pass::BlurX | Pass::BlurY => blur_words_ok(stage.words.as_ref()),
    }
}

fn format_line(prefilter: u64, blur_x: u64, blur_y: u64, theirs: u64) -> Option<String> {
    (prefilter + blur_x + blur_y > 0).then(|| {
        format!(
            "alpha transmission blur: {prefilter} prefilter, {blur_x} blur-X, {blur_y} blur-Y with our programs, {theirs} with the pack's (XIAOHU_NATIVE_FAST_ALPHA_BLUR=0: always)"
        )
    })
}

/// Summary line for the periodic report (`render/hooks.rs`).
pub(super) fn line() -> Option<String> {
    format_line(
        PREFILTER_COUNT.swap(0, Relaxed),
        BLUR_X_COUNT.swap(0, Relaxed),
        BLUR_Y_COUNT.swap(0, Relaxed),
        THEIRS.swap(0, Relaxed),
    )
}

impl Recorder {
    /// Right before the dispatch: swaps in our stand-in for `CS_AlphTransmissionPrefilterMip`, `BlurGaussianX`, or `BlurGaussianY`.
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], behind [`Recorder::arguments`] for the pipeline `made`.
    pub(super) unsafe fn alpha_blur_by_hand(&mut self, list: &ID3D12GraphicsCommandList7, made: &Made, pass: Pass) {
        if !has_expected_words(pass, &made.plan) {
            THEIRS.fetch_add(1, Relaxed);
            return;
        }
        // SAFETY: `list` is open behind `Recorder::arguments` with `made`'s root signature set.
        if unsafe { pass.stand_in().set(&self.shared().device, made, list) } {
            self.forget_pipeline();
            match pass {
                Pass::Prefilter => PREFILTER_COUNT.fetch_add(1, Relaxed),
                Pass::BlurX => BLUR_X_COUNT.fetch_add(1, Relaxed),
                Pass::BlurY => BLUR_Y_COUNT.fetch_add(1, Relaxed),
            };
        } else {
            THEIRS.fetch_add(1, Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::plan::WordsAt;
    use super::*;

    #[test]
    fn only_the_three_programs_are_meant() {
        assert_eq!(known(PREFILTER), Some(Pass::Prefilter));
        assert_eq!(known(BLUR_X), Some(Pass::BlurX));
        assert_eq!(known(BLUR_Y), Some(Pass::BlurY));
        for other in [0x559f_b027_c6d5_b1db, 0x2c35_92e9_bbad_543f, 0] {
            assert_eq!(known(other), None, "{other:016x}");
        }
        if std::env::var_os("XIAOHU_NATIVE_FAST_ALPHA_BLUR").is_none() && std::env::var_os("XIAOHU_NATIVE_PC_PARTS").is_none() {
            assert_eq!(of(PREFILTER), None);
        }
    }

    #[test]
    fn refuses_if_any_program_is_uncompiled() {
        assert_eq!(refuses(b"DXBC", b"DXBC", b"DXBC"), None);
        assert!(refuses(b"", b"DXBC", b"DXBC").is_some());
        assert!(refuses(b"DXBC", b"", b"DXBC").is_some());
        assert!(refuses(b"DXBC", b"DXBC", b"").is_some());
    }

    #[test]
    fn blur_words_check_requires_mip_index_constant() {
        let with = Words {
            at: WordsAt::Constants { param: 0 },
            count: 8,
            from: vec![
                (5, Source::Table { slot: 1, packed: false }),
                (6, Source::Constant { slot: 2, dword: 0 }),
                (7, Source::RawShifts),
            ],
        };
        let without = Words {
            at: WordsAt::Constants { param: 0 },
            count: 8,
            from: vec![(5, Source::Table { slot: 1, packed: false }), (7, Source::RawShifts)],
        };
        assert!(blur_words_ok(Some(&with)));
        assert!(!blur_words_ok(Some(&without)));
        assert!(!blur_words_ok(None));
    }

    #[test]
    fn raw_shifts_check_requires_matching_shift_indices() {
        use super::super::desc::Stage;
        use super::super::plan::{Run, TableRawSrv, TableView};
        let stage = StagePlan {
            stage: Stage::Compute,
            words: None,
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_cbvs: Vec::new(),
            cbvs: Vec::new(),
            raw_srvs: vec![TableRawSrv { shift_index: 0, slot: 0, entry: 38, max_bytes: 0, param: 2 }],
            structures: Vec::new(),
            pool: None,
            srvs: vec![Run {
                param: 3,
                count: 1,
                views: vec![(0, TableView { shift_index: 15, slot: 1, entry: 0, shape: 11 })],
                is_half: vec![false],
            }],
            uavs: Vec::new(),
            samplers: Vec::new(),
            halves: Vec::new(),
            half_ranges: Vec::new(),
            halves_index: Default::default(),
        };
        assert!(raw_shifts_ok(Pass::Prefilter, &stage));
        assert!(raw_shifts_ok(Pass::BlurX, &stage));
        assert!(raw_shifts_ok(Pass::BlurY, &stage));

        let mut wrong_exp = stage.clone();
        wrong_exp.raw_srvs[0].shift_index = 1;
        assert!(!raw_shifts_ok(Pass::Prefilter, &wrong_exp));
        assert!(!raw_shifts_ok(Pass::BlurX, &wrong_exp));

        let mut wrong_dims = stage.clone();
        wrong_dims.srvs[0].views[0].1.shift_index = 14;
        assert!(raw_shifts_ok(Pass::Prefilter, &wrong_dims));
        assert!(!raw_shifts_ok(Pass::BlurX, &wrong_dims));
        assert!(!raw_shifts_ok(Pass::BlurY, &wrong_dims));
    }

    #[test]
    fn format_line_reports_counts_and_omits_zero() {
        assert_eq!(format_line(0, 0, 0, 0), None);
        let s = format_line(60, 300, 300, 11).unwrap();
        assert!(s.contains("60 prefilter, 300 blur-X, 300 blur-Y") && s.contains("11 with the pack's"), "{s}");
    }

    #[test]
    fn embedded_programs_are_valid_dxbc_or_empty() {
        for code in [PREFILTER_PROGRAM, BLUR_X_PROGRAM, BLUR_Y_PROGRAM] {
            assert!(
                code.is_empty()
                    || (code.len() >= 28
                        && code.starts_with(b"DXBC")
                        && u32::from_le_bytes(code[24..28].try_into().unwrap()) as usize == code.len())
            );
        }
    }
}
