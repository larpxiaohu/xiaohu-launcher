//! Clean native compute stand-in for `CS_ScreenProbes_RadianceSpatialFilter` (`8cb27ccf2d50c606`)
//! (`XIAOHU_NATIVE_FAST_SPATIAL_FILTER=1`, `spatial_filter_fast` among the parts that take turns; off until measured).
//!
//! At 2560x1440 active frames, `CS_ScreenProbes_RadianceSpatialFilter` takes `0.200-0.232 ms` (`SM=57.2%`, `L1=31.6%`,
//! `occcs=32.2%` in Nsight `programs.csv`). In `render.pack`, the translated DXIL (`8cb27ccf2d50c606.3.0.dxil`, 22,552 B,
//! 2,482 lines of LLVM IR):
//! * executes Loop 3 (3x3 local radiance variance within the same 8x8 probe) with 8 global `textureLoad(t2)` calls and
//!   6 duplicate `rawBufferLoad(t129)` calls per thread = 512 global texture loads/probe (~7.37M/frame at 1440p) even
//!   though every thread already loaded its own `(tx, ty)` texel before existing Barrier #1;
//! * computes probe-mean irradiance and fallback accumulators on all 64 threads inside both Loop 1 and the 5x5x4 Loop 2
//!   (carrying 15 live-across-loop VGPRs per thread) even though only thread `(0, 0)` ever reads them;
//! * reloads `t128[1812]` inside the innermost 5x5x4 loop, loads `t10` exposure twice, `t131` twice, `t129` seven times,
//!   and emits 27 non-fast IEEE `fdiv`s, 64 legacy-mul zero checks, a 35-op software Newton-Raphson divide, and 2 LDS
//!   `atomicrmw add`s (one of which unconditionally adds `2047` on all 64 lanes = constant `131,008`).
//!
//! Our stand-in (`shaders/programs/8cb27ccf2d50c606.fast.compute.hlsl`) is bit-exact, runs `[WaveSize(32)] [numthreads(8,8,1)]`,
//! caches the 8x8 probe radiance in `groupshared float3 g_rad[64]` (0 global loads in Loop 3, 0 extra barriers), offloads
//! thread-`(0,0)`-only mean accumulators to `groupshared` (freeing 15 VGPRs across Loop 2 for all 64 lanes), hoists
//! `t128[1812]` and deduplicates raw/texture loads, and replaces the 2 LDS atomics with `WaveActiveSum`.
//!
//! Built from `shaders/programs/8cb27ccf2d50c606.fast.compute.hlsl` via:
//! `dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -Fo 8cb27ccf2d50c606.fast.dxil 8cb27ccf2d50c606.fast.compute.hlsl`
//! If empty, or if a pack binds different registers/constants/slot-views, the pack's own program runs.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

use super::pipelines::Made;
use super::plan::{Plan, Run, Source, StagePlan, Words};
use super::recorder::Recorder;
use super::stand_in::{StandIn, Wants};
use crate::engine::parts::SPATIAL_FILTER_FAST;

/// `CS_ScreenProbes_RadianceSpatialFilter`.
pub(super) const FILTER: u64 = 0x8cb2_7ccf_2d50_c606;

pub(super) const PROGRAM: &[u8] = include_bytes!("../../shaders/programs/8cb27ccf2d50c606.fast.dxil");

/// Exact registers of `8cb27ccf2d50c606.3.0.bind` (`render.pack`, USUAL).
const WANTS: Wants = Wants {
    constants: &[(1, 16)],
    raw: &[(0, 28), (0, 23), (1, 3), (0, 38)],
    read: &[
        (0, 35), (1, 4), (1, 8), (1, 6), (1, 0), (1, 1), (1, 2), (1, 5), (1, 7), (1, 9), (0, 80), (0, 65),
    ],
    written: &[(1, 10), (1, 11), (1, 12)],
    shifts: 7,
    table_1: Some(5),
};

static FAST: StandIn = StandIn::new("screen probes spatial filter", PROGRAM, WANTS);

static OURS: AtomicU64 = AtomicU64::new(0);
static THEIRS: AtomicU64 = AtomicU64::new(0);

fn refuses(program: &[u8]) -> Option<&'static str> {
    program.is_empty().then_some("shaders/programs/8cb27ccf2d50c606.fast.dxil was never compiled")
}

fn is_there() -> bool {
    static THERE: OnceLock<bool> = OnceLock::new();
    *THERE.get_or_init(|| {
        if !SPATIAL_FILTER_FAST.wanted() {
            return false;
        }
        let why = refuses(PROGRAM);
        match why {
            Some(why) => SPATIAL_FILTER_FAST.is_not(why),
            None => SPATIAL_FILTER_FAST.is_there("CS_ScreenProbes_RadianceSpatialFilter runs our fast native stand-in"),
        }
        why.is_none()
    })
}

/// Whether `hash` is `CS_ScreenProbes_RadianceSpatialFilter` and our stand-in is on just now.
#[inline]
pub(super) fn of(hash: u64) -> bool {
    if hash != FILTER || !is_there() {
        return false;
    }
    if super::card::is_nvidias() && SPATIAL_FILTER_FAST.works() {
        true
    } else {
        THEIRS.fetch_add(1, Relaxed);
        false
    }
}

/// Extra `b0, space0` word (`FirstGroupX` at word 6) and `t252` heap slot views `(1, 13)` / `(1, 14)`.
fn words_ok(words: Option<&Words>) -> bool {
    words.is_some_and(|w| w.from.contains(&(6, Source::FirstGroupX)))
}

/// Verifies the six raw buffer views carry the exact `RawShifts` bit slots hardcoded in `8cb27ccf2d50c606.fast.compute.hlsl`:
/// `t128..t131` (`(0,28),(0,23),(1,3),(0,38)`) = `0..3`, `t0` (`(0,35)`) = `15`, `t1` (`(1,4)`) = `14`.
fn raw_shifts_ok(stage: &StagePlan) -> bool {
    let has_raw = |target: (u8, u32, u8)| stage.raw_srvs.iter().any(|r| (r.slot, r.entry, r.shift_index) == target);
    let has_srv = |runs: &[Run], target: (u8, u32, u8)| {
        runs.iter().flat_map(|run| &run.views).any(|(_, v)| (v.slot, v.entry, v.shift_index) == target)
    };
    has_raw((0, 28, 0))
        && has_raw((0, 23, 1))
        && has_raw((1, 3, 2))
        && has_raw((0, 38, 3))
        && has_srv(&stage.srvs, (0, 35, 15))
        && has_srv(&stage.srvs, (1, 4, 14))
}

fn plan_ok(plan: &Plan) -> bool {
    plan.stages.first().is_some_and(|stage| words_ok(stage.words.as_ref()) && raw_shifts_ok(stage))
        && plan.system.is_some()
        && plan.slot_entries.contains(&(1, 13))
        && plan.slot_entries.contains(&(1, 14))
}

fn format_line(ours: u64, theirs: u64) -> Option<String> {
    (ours + theirs > 0).then(|| {
        format!(
            "screen probes spatial filter: {ours} passes with our program, {theirs} with the pack's (XIAOHU_NATIVE_FAST_SPATIAL_FILTER=0: always)"
        )
    })
}

/// Summary line for the periodic report (`render/hooks.rs`).
pub(super) fn line() -> Option<String> {
    format_line(OURS.swap(0, Relaxed), THEIRS.swap(0, Relaxed))
}

impl Recorder {
    /// Right before the dispatch: swaps in our stand-in for `CS_ScreenProbes_RadianceSpatialFilter` (`8cb27ccf2d50c606`).
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], behind [`Recorder::arguments`] for the pipeline `made`.
    pub(super) unsafe fn spatial_filter_by_hand(&mut self, list: &ID3D12GraphicsCommandList7, made: &Made) {
        if !plan_ok(&made.plan) {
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
                (5, Source::Table { slot: 1, packed: true }),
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
        if std::env::var_os("XIAOHU_NATIVE_FAST_SPATIAL_FILTER").is_none() && std::env::var_os("XIAOHU_NATIVE_PC_PARTS").is_none() {
            assert!(!of(FILTER));
        }
        assert!(!of(0x1171_43a2_78e9_a631));
        assert!(!of(0));
    }

    #[test]
    fn format_line_reports_counts_and_omits_zero() {
        assert_eq!(format_line(0, 0), None);
        let s = format_line(180, 4).unwrap();
        assert!(s.contains("180 passes with our program") && s.contains("4 with the pack's"), "{s}");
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
