//! Clean native compute stand-in for `CS_ScreenProbes_EvaluateRayRequests_RayBinning` (`cb6adcc6da2613ff`)
//! (`XIAOHU_NATIVE_FAST_EVAL_RAYS=1`, `eval_rays_fast` among the parts that take turns; off until measured).
//!
//! At 2560x1440 active frames, `CS_ScreenProbes_EvaluateRayRequests_RayBinning` dispatches `[25920, 1, 1]`
//! (829,440 threads, `0.07-0.08 ms`, `L1=30.8%`, `occcs=34.5%`). All 32 threads in a `[32, 1, 1]` wave share ONE
//! screen probe (`probeIdx = groupIdx >> 2`), yet the translated DXIL (`cb6adcc6da2613ff.3.0.dxil`, 13,632 B,
//! 1,374 lines of LLVM IR):
//! * executes up to 32 contending global `InterlockedAdd` atomics per wave on the EXACT SAME 4 bytes of `u1`
//!   (`probeIdx * 4`) and up to 32 contending global `InterlockedAdd` atomics per wave on the SAME 8 `dirBin`
//!   counters of `u0` (since `tileIdx` is 100% wave-uniform!);
//! * emits software 7-op GCN trig range reduction, 13 non-fast IEEE `fdiv`s, and redundant raw-shift clamping.
//!
//! Our stand-in (`shaders/programs/cb6adcc6da2613ff.fast.compute.hlsl`) is bit-exact, runs `[WaveSize(32)] [numthreads(32,1,1)]`,
//! coalesces `u1` global atomics via `WaveActiveSum` (up to 32x fewer atomics), coalesces `u0` ray-bin atomics per
//! `dirBin` via SM 6.5 `WaveMatch` + `countbits` (at most 1 atomic per active `dirBin` per wave), uses native `sincos()`
//! and fast `rcp()`, and keeps all probe-uniform loads scalarized across the wave.
//!
//! Built from `shaders/programs/cb6adcc6da2613ff.fast.compute.hlsl` via:
//! `dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -Fo cb6adcc6da2613ff.fast.dxil cb6adcc6da2613ff.fast.compute.hlsl`
//! If empty, or if a pack binds different registers/constants, the pack's own program runs.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

use super::pipelines::Made;
use super::plan::{Plan, Run, Source, StagePlan, Words};
use super::recorder::Recorder;
use super::stand_in::{StandIn, Wants};
use crate::engine::parts::EVAL_RAYS_FAST;

/// `CS_ScreenProbes_EvaluateRayRequests_RayBinning`.
pub(super) const EVAL_RAYS: u64 = 0xcb6a_dcc6_da26_13ff;

pub(super) const PROGRAM: &[u8] = include_bytes!("../../shaders/programs/cb6adcc6da2613ff.fast.dxil");

/// Exact registers of `cb6adcc6da2613ff.3.0.bind` (`render.pack`, USUAL).
const WANTS: Wants = Wants {
    constants: &[(1, 16), (1, 15)],
    raw: &[(1, 3), (0, 23), (0, 28), (0, 31), (0, 38)],
    read: &[
        (0, 8), (0, 49), (1, 4), (1, 7), (0, 58), (0, 65), (0, 70), (0, 86),
        (0, 94), (0, 95), (1, 0), (1, 2), (1, 5), (1, 6), (1, 8), (1, 9),
    ],
    written: &[(1, 10), (1, 14), (1, 13), (1, 11), (1, 12)],
    shifts: 7,
    table_1: Some(5),
};

static FAST: StandIn = StandIn::new("screen probes evaluate ray requests", PROGRAM, WANTS);

static OURS: AtomicU64 = AtomicU64::new(0);
static THEIRS: AtomicU64 = AtomicU64::new(0);

fn refuses(program: &[u8]) -> Option<&'static str> {
    program.is_empty().then_some("shaders/programs/cb6adcc6da2613ff.fast.dxil was never compiled")
}

fn is_there() -> bool {
    static THERE: OnceLock<bool> = OnceLock::new();
    *THERE.get_or_init(|| {
        if !EVAL_RAYS_FAST.wanted() {
            return false;
        }
        let why = refuses(PROGRAM);
        match why {
            Some(why) => EVAL_RAYS_FAST.is_not(why),
            None => EVAL_RAYS_FAST.is_there("CS_ScreenProbes_EvaluateRayRequests_RayBinning runs our fast native stand-in"),
        }
        why.is_none()
    })
}

/// Whether `hash` is `CS_ScreenProbes_EvaluateRayRequests_RayBinning` and our stand-in is on just now.
#[inline]
pub(super) fn of(hash: u64) -> bool {
    if hash != EVAL_RAYS || !is_there() {
        return false;
    }
    if super::card::is_nvidias() && EVAL_RAYS_FAST.works() {
        true
    } else {
        THEIRS.fetch_add(1, Relaxed);
        false
    }
}

/// Extra `b0, space0` word (`FirstGroupX` at word 6).
fn words_ok(words: Option<&Words>) -> bool {
    words.is_some_and(|w| w.from.contains(&(6, Source::FirstGroupX)))
}

/// Verifies all ten raw buffer views carry the exact `RawShifts` bit slots hardcoded in `cb6adcc6da2613ff.fast.compute.hlsl`:
/// `t128..t132` = `0..4`, `t0..t2` = `15, 14, 13`, `u0..u1` = `12, 11`.
fn raw_shifts_ok(stage: &StagePlan) -> bool {
    let has_raw = |target: (u8, u32, u8)| stage.raw_srvs.iter().any(|r| (r.slot, r.entry, r.shift_index) == target);
    let has_view = |runs: &[Run], target: (u8, u32, u8)| {
        runs.iter().flat_map(|run| &run.views).any(|(_, v)| (v.slot, v.entry, v.shift_index) == target)
    };
    has_raw((1, 3, 0))
        && has_raw((0, 23, 1))
        && has_raw((0, 28, 2))
        && has_raw((0, 31, 3))
        && has_raw((0, 38, 4))
        && has_view(&stage.srvs, (0, 8, 15))
        && has_view(&stage.srvs, (0, 49, 14))
        && has_view(&stage.srvs, (1, 4, 13))
        && has_view(&stage.uavs, (1, 10, 12))
        && has_view(&stage.uavs, (1, 14, 11))
}

fn has_expected_words(plan: &Plan) -> bool {
    plan.stages.first().is_some_and(|stage| words_ok(stage.words.as_ref()) && raw_shifts_ok(stage))
}

fn format_line(ours: u64, theirs: u64) -> Option<String> {
    (ours + theirs > 0).then(|| {
        format!(
            "screen probes eval rays: {ours} passes with our program, {theirs} with the pack's (XIAOHU_NATIVE_FAST_EVAL_RAYS=0: always)"
        )
    })
}

/// Summary line for the periodic report (`render/hooks.rs`).
pub(super) fn line() -> Option<String> {
    format_line(OURS.swap(0, Relaxed), THEIRS.swap(0, Relaxed))
}

impl Recorder {
    /// Right before the dispatch: swaps in our stand-in for `CS_ScreenProbes_EvaluateRayRequests_RayBinning` (`cb6adcc6da2613ff`).
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], behind [`Recorder::arguments`] for the pipeline `made`.
    pub(super) unsafe fn eval_rays_by_hand(&mut self, list: &ID3D12GraphicsCommandList7, made: &Made) {
        if !has_expected_words(&made.plan) {
            THEIRS.fetch_add(1, Relaxed);
            return;
        }
        // SAFETY: `list` is open behind `Recorder::arguments` with `made`'s root signature set.
        if unsafe { FAST.set(&self.shared().device, made, list) } {
            self.forget_pipeline();
            OURS.fetch_add(1, Relaxed);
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
    fn refuses_only_empty_program() {
        assert!(refuses(b"").is_some());
        assert_eq!(refuses(b"DXBC"), None);
    }

    #[test]
    fn words_check_requires_first_group_x_at_word_6() {
        let ok = Words {
            at: WordsAt::Constants { param: 0 },
            count: 8,
            from: vec![
                (5, Source::Table { slot: 1, packed: false }),
                (6, Source::FirstGroupX),
                (7, Source::RawShifts),
            ],
        };
        assert!(words_ok(Some(&ok)));
        assert!(!words_ok(None));
        let mut missing = ok.clone();
        missing.from.remove(1);
        assert!(!words_ok(Some(&missing)));
    }

    #[test]
    fn nothing_stands_in_when_unasked() {
        if std::env::var_os("XIAOHU_NATIVE_FAST_EVAL_RAYS").is_none() && std::env::var_os("XIAOHU_NATIVE_PC_PARTS").is_none() {
            assert!(!of(EVAL_RAYS));
        }
        assert!(!of(0x8cb2_7ccf_2d50_c606));
        assert!(!of(0));
    }

    #[test]
    fn format_line_reports_counts_and_omits_zero() {
        assert_eq!(format_line(0, 0), None);
        let s = format_line(180, 3).unwrap();
        assert!(s.contains("180 passes with our program") && s.contains("3 with the pack's"), "{s}");
    }

    #[test]
    fn embedded_program_is_valid_dxbc_or_empty() {
        assert!(
            PROGRAM.is_empty()
                || (PROGRAM.len() >= 28
                    && PROGRAM.starts_with(b"DXBC")
                    && u32::from_le_bytes(PROGRAM[24..28].try_into().unwrap()) as usize == PROGRAM.len())
        );
    }
}
