//! The local-exposure brightness grid (`fd46520032208bed`, `CS_ComputeLuminanceBilateralGrid`): a compute program by hand in the place
//! of the translation (`XIAOHU_NATIVE_FAST_BILATERAL_GRID=1`, `bilateral_grid_fast` among the parts that take turns; on by itself on NVIDIA via `SAVINGS`).
//!
//! The translation runs 64 threads (2 warps) per 64x64 pixel tile with 8,196 bytes of bank-conflicted group memory, 8,192 `seq_cst` LDS atomics
//! per tile, and inner-loop `adapt_tex`/`exposure_buf`/`log2`/gradient recomputation (`warps 9.0 / 48` = 18.8% occupancy on RTX 4070; ~0.099 to
//! 0.100 ms a frame at 2560x1440, and 0.31 to 0.33 ms on RX 9060 XT).
//!
//! Ours (`shaders/programs/fd46520032208bed.fast.compute.hlsl`) runs 256 threads (8 Wave32 warps) per 64x64 tile: 4x fewer serial pixels per
//! thread (16 vs 64), 3,648 bytes of stride-33 padded per-warp histograms and SoA precomputed tile gradients (zero bank conflicts, 2 barriers),
//! hoisted `adapt_tex`/`exposure_buf`/`log2`, and a warp-uniform `WaveActiveAllEqual` + `WaveActiveSum` fast path.
//! Algorithm and constant layout after `doomsday-native/doomsday` (commit `e96a388f`, `cs_bilateral_grid.hlsl`, GPL-3.0-or-later).
//!
//! It binds the same registers as the pack's own program ([`super::stand_in`]): no pack is made anew, and the pipeline state is compiled on a
//! background thread when the first list asks. Until ready, or with any pack that binds otherwise, or when `XIAOHU_NATIVE_POSTFX_GUIDE=0`
//! strips or scales the screen gradient or overlay inside the pack's own grid, the pack's program runs.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

use super::pipelines::Made;
use super::plan::{Plan, Run};
use super::recorder::Recorder;
use super::stand_in::{StandIn, Wants};
use crate::engine::parts::BILATERAL_GRID_FAST;

/// `CS_ComputeLuminanceBilateralGrid`.
pub(super) const HASH: u64 = 0xfd46_5200_3220_8bed;

pub(super) const PROGRAM: &[u8] = include_bytes!("../../shaders/programs/fd46520032208bed.fast.dxil");

/// Registers as the usual pack has them (`render.pack`, `fd46520032208bed`).
const WANTS: Wants = Wants {
    constants: &[(1, 4)],
    raw: &[(0, 4)],
    read: &[(1, 0), (1, 1), (1, 2)],
    written: &[(1, 3)],
    shifts: 6,
    table_1: Some(5),
};

static BY_HAND: StandIn = StandIn::new("the local-exposure brightness grid", PROGRAM, WANTS);

/// Passes that ran with ours since the last line, and with the pack's (ours was not ready, declined, or held off for a turn).
static OURS: AtomicU64 = AtomicU64::new(0);
static THEIRS: AtomicU64 = AtomicU64::new(0);

/// Why our stand-in must decline for this run, if at all.
fn refuse_reason_for(
    program: &[u8],
    guide: Option<&str>,
    strength: Option<&str>,
    no_gradient: Option<&str>,
    no_overlay: Option<&str>,
) -> Option<&'static str> {
    if program.is_empty() {
        return Some("the compiled program is not built yet (`native/tools/bilateral-grid.ps1`)");
    }
    // With `XIAOHU_NATIVE_POSTFX_GUIDE=0` and F1 screen gradient/overlay stripped or scaled below 100%,
    // the pack's own translated `fd46520032208bed` has those effects patched out; let the pack's run.
    let guide_off = guide == Some("0");
    let scaled: Option<u8> = strength
        .and_then(|s| s.parse().ok())
        .filter(|v| matches!(v, 0 | 25 | 50 | 75 | 100));
    let strips_grid = scaled.map_or_else(|| no_gradient == Some("1") || no_overlay == Some("1"), |s| s < 100);
    if guide_off && strips_grid {
        return Some("XIAOHU_NATIVE_POSTFX_GUIDE=0 strips or scales the screen gradient or overlay inside the pack's own grid");
    }
    None
}

fn available() -> bool {
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| {
        let env = |name: &str| std::env::var(name).ok();
        let (guide, strength, no_grad, no_ovl) = (
            env("XIAOHU_NATIVE_POSTFX_GUIDE"),
            env("XIAOHU_NATIVE_DARKENING_STRENGTH"),
            env("XIAOHU_NATIVE_NO_SCREEN_GRADIENT"),
            env("XIAOHU_NATIVE_NO_SCREEN_OVERLAY"),
        );
        match refuse_reason_for(PROGRAM, guide.as_deref(), strength.as_deref(), no_grad.as_deref(), no_ovl.as_deref()) {
            None => true,
            Some(why) => {
                tracing::warn!("the local-exposure brightness grid: without our program: {why}");
                false
            }
        }
    })
}

fn wanted() -> bool {
    static WANTED: OnceLock<bool> = OnceLock::new();
    *WANTED.get_or_init(|| BILATERAL_GRID_FAST.wanted() && available())
}

/// Extra plan invariants beyond [`super::stand_in::fits`]: no heap/system/half-packed views, contiguous
/// SRV/UAV register runs, and `t128, space1` (`exposure_buf`) shift at `RawShifts` index 0 (bits 0..1).
fn plan_extra_ok(plan: &Plan) -> bool {
    let [stage] = &plan.stages[..] else { return false };
    if plan.heap_views.is_some() || plan.system.is_some() || !stage.halves.is_empty() {
        return false;
    }
    if !stage.raw_srvs.first().is_some_and(|raw| raw.shift_index == 0) {
        return false;
    }
    let packed = |runs: &[Run]| {
        runs.iter().all(|run| run.count as usize == run.views.len() && run.views.iter().enumerate().all(|(i, (off, _))| *off == i as u32))
    };
    packed(&stage.srvs) && packed(&stage.uavs)
}

/// Ours for `fd46520032208bed`, if asked for (and currently active during `PC_PARTS` turns) and available.
#[inline]
pub(super) fn of(hash: u64) -> Option<&'static StandIn> {
    if hash != HASH || !wanted() {
        return None;
    }
    if BILATERAL_GRID_FAST.on() {
        Some(&BY_HAND)
    } else {
        THEIRS.fetch_add(1, Relaxed);
        None
    }
}

/// For the log: since the last time.
pub(super) fn line() -> Option<String> {
    said(OURS.swap(0, Relaxed), THEIRS.swap(0, Relaxed))
}

fn said(ours: u64, theirs: u64) -> Option<String> {
    (ours > 0).then(|| {
        format!(
            "the local-exposure brightness grid: {ours} passes with our program, {theirs} with the pack's (XIAOHU_NATIVE_FAST_BILATERAL_GRID=0: always)"
        )
    })
}

impl Recorder {
    /// Right before the dispatch: our program in the place of the title's, with everything that was put together for that.
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], behind [`Recorder::arguments`] for the pipeline `made`.
    pub(super) unsafe fn bilateral_grid_by_hand(&mut self, list: &ID3D12GraphicsCommandList7, made: &Made, ours: &'static StandIn) {
        if !plan_extra_ok(&made.plan) {
            THEIRS.fetch_add(1, Relaxed);
            return;
        }
        // SAFETY: `list` is open behind `Recorder::arguments` with `made`'s root signature set.
        if unsafe { ours.set(&self.shared().device, made, list) } {
            self.forget_pipeline();
            OURS.fetch_add(1, Relaxed);
        } else {
            THEIRS.fetch_add(1, Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_bilateral_grid_hash_matches() {
        for other in [0, 0x7c64_9c42_2f62_08e4, 0x53bf_43a0_0000_0000, 0xbe6c_e5d8_49d5_1127] {
            assert!(of(other).is_none(), "{other:016x}");
        }
        if std::env::var_os("XIAOHU_NATIVE_FAST_BILATERAL_GRID").is_none() && std::env::var_os("XIAOHU_NATIVE_PC_PARTS").is_none() {
            assert!(of(HASH).is_none());
        }
    }

    #[test]
    fn compiled_program_is_valid_dxbc_when_present() {
        if PROGRAM.is_empty() {
            return;
        }
        let is_one = PROGRAM.len() >= 28
            && PROGRAM.starts_with(b"DXBC")
            && u32::from_le_bytes(PROGRAM[24..28].try_into().unwrap()) as usize == PROGRAM.len();
        assert!(is_one, "fd46520032208bed.fast.dxil has to be made from its source (`native/tools/bilateral-grid.ps1`)");
    }

    #[test]
    fn refuses_empty_program_and_unstripped_guide_mismatch() {
        let non_empty = b"DXBC";
        assert!(refuse_reason_for(b"", None, None, None, None).is_some());
        assert_eq!(refuse_reason_for(non_empty, None, None, None, None), None);
        assert_eq!(refuse_reason_for(non_empty, Some("1"), None, Some("1"), None), None);
        assert_eq!(refuse_reason_for(non_empty, None, Some("50"), None, None), None);
        assert_eq!(refuse_reason_for(non_empty, Some("0"), None, None, None), None);
        assert_eq!(refuse_reason_for(non_empty, Some("0"), Some("100"), None, None), None);
        assert!(refuse_reason_for(non_empty, Some("0"), None, Some("1"), None).is_some());
        assert!(refuse_reason_for(non_empty, Some("0"), None, None, Some("1")).is_some());
        assert!(refuse_reason_for(non_empty, Some("0"), Some("50"), None, None).is_some());
        assert!(refuse_reason_for(non_empty, Some("0"), Some("0"), None, None).is_some());
    }

    #[test]
    fn source_bindings_match_wants() {
        const SOURCE: &str = include_str!("../../shaders/programs/fd46520032208bed.fast.compute.hlsl");
        for needle in [
            "register(b0, space0)",
            "register(b128, space1)",
            "register(t128, space1)",
            "register(t0, space2)",
            "register(t1, space2)",
            "register(t2, space2)",
            "register(u0, space2)",
            "register(s0, space0)",
            "[WaveSize(32)]",
            "[numthreads(16, 16, 1)]",
        ] {
            assert!(SOURCE.contains(needle), "missing {needle} in fd46520032208bed.fast.compute.hlsl");
        }
        assert_eq!(BY_HAND.reads(0), Some((1, 0)));
        assert_eq!(BY_HAND.reads(1), Some((1, 1)));
        assert_eq!(BY_HAND.reads(2), Some((1, 2)));
        assert_eq!(BY_HAND.reads(3), None);
    }

    #[test]
    fn plan_extra_rejects_heap_system_halves_gaps_and_shift_mismatch() {
        use super::super::desc::Stage;
        use super::super::plan::{Source, StagePlan, TableCbv, TableRawSrv, TableView, Words, WordsAt};
        let run = |views: &[(u8, u32)]| Run {
            param: 0,
            count: views.len() as u32,
            views: views
                .iter()
                .enumerate()
                .map(|(n, &(slot, entry))| (n as u32, TableView { shift_index: 0xff, slot, entry, shape: 2 }))
                .collect(),
            is_half: vec![false; views.len()],
        };
        let stage = StagePlan {
            stage: Stage::Compute,
            words: Some(Words {
                at: WordsAt::Constants { param: 0 },
                count: 8,
                from: vec![(5, Source::Table { slot: 1, packed: false }), (6, Source::RawShifts)],
            }),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_cbvs: Vec::new(),
            cbvs: vec![TableCbv { slot: 1, entry: 4, param: 1 }],
            raw_srvs: vec![TableRawSrv { shift_index: 0, slot: 0, entry: 4, max_bytes: 0, param: 2 }],
            structures: Vec::new(),
            pool: None,
            srvs: vec![run(WANTS.read)],
            uavs: vec![run(WANTS.written)],
            samplers: Vec::new(),
            halves: Vec::new(),
            half_ranges: Vec::new(),
            halves_index: Default::default(),
        };
        let base = Plan {
            slot_entries: Vec::new(),
            slot_ranges: Vec::new(),
            slot_index: Default::default(),
            system: None,
            heap_views: None,
            stages: vec![stage],
            dwords: 0,
        };
        assert!(BY_HAND.takes(&base) && plan_extra_ok(&base));
        assert!(!plan_extra_ok(&Plan { heap_views: Some(0), ..base.clone() }));
        assert!(!plan_extra_ok(&Plan { system: Some(0), ..base.clone() }));
        let mut with_halves = base.clone();
        with_halves.stages[0].halves.push((1, 0));
        assert!(!plan_extra_ok(&with_halves));
        let mut gapped = base.clone();
        gapped.stages[0].srvs[0].count += 1;
        assert!(!plan_extra_ok(&gapped));
        let mut shifted = base.clone();
        shifted.stages[0].raw_srvs[0].shift_index = 1;
        assert!(!plan_extra_ok(&shifted));
    }

    #[test]
    fn the_log_says_nothing_where_ours_never_ran() {
        assert_eq!((said(0, 0), said(0, 42)), (None, None));
        assert!(said(120, 3).unwrap().contains("120 passes with our program, 3 with the pack's"));
    }
}
