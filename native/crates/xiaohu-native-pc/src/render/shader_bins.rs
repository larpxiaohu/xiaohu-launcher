//! Clean native compute stand-in for `CS_GenerateShaderBinOffsets` (`8dd8d739047fe557`)
//! (`XIAOHU_NATIVE_FAST_SHADER_BINS=1`, `shader_bins_fast` among the parts that take turns; off until measured).
//!
//! `CS_GenerateShaderBinOffsets` dispatches `[257, 1, 1]` (16,448 threads covering 16,385-16,386 shader bin
//! slots) 4 to 7 times per frame across probes, opaque reflections, water reflections, and glass reflections,
//! regardless of render resolution. In `render.pack`, the translated DXIL (`8dd8d739047fe557.3.0.dxil`, 670
//! lines of LLVM IR):
//! * reads `t_meta` at `bin_id * 116` (1.90 MB strided span = 16,384 cache-line misses per dispatch) BEFORE
//!   checking whether `count != 0` â€" even though 16,384 of 16,386 bins are empty without ray tracing (and
//!   >98% are empty with rays on);
//! * executes serialized global `InterlockedAdd(u_totals, 0)` on the same 8 bytes from all 257 groups even
//!   when a group's bin-count sum is zero;
//! * inserts 34 `GroupMemoryBarrierWithGroupSync` barriers and an LDS atomic wave-ID counter from
//!   Wave64-on-Wave32 emulation, plus 64-bit integer emulation for `(count + tile - 1) / tile`.
//!
//! Our stand-in (`shaders/programs/8dd8d739047fe557.fast.compute.hlsl`) runs wave-size-agnostically
//! (Wave4/16/32/64), declares all six typed buffer views as `TypedBuffer<4xF32>` (`Buffer<float4>` /
//! `RWBuffer<float4>` matching `render.pack` and `render/decode.rs` `as_float(39)`), clears `u_offsets0/1`
//! unconditionally on empty groups before returning (zero `t_meta` reads, zero global atomics, zero stale
//! offsets), writes `u_offsets0/1` unconditionally for every in-bounds bin on non-empty groups, prewarms
//! during `AHEAD` pipeline preparation (no compile during play), and uses at most 2 barriers (0 on Wave64).
//!
//! Built from `shaders/programs/8dd8d739047fe557.fast.compute.hlsl` via:
//! `dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -Fo 8dd8d739047fe557.fast.dxil 8dd8d739047fe557.fast.compute.hlsl`
//! If empty, or if a pack binds different registers/constants, the pack's own program runs.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

use super::pipelines::Made;
use super::plan::{Plan, Run, Source, StagePlan, Words};
use super::recorder::Recorder;
use super::stand_in::{StandIn, Wants};
use crate::engine::parts::SHADER_BINS_FAST;

/// `CS_GenerateShaderBinOffsets`.
pub(super) const OFFSETS: u64 = 0x8dd8_d739_047f_e557;

pub(super) const PROGRAM: &[u8] = include_bytes!("../../shaders/programs/8dd8d739047fe557.fast.dxil");

/// Exact registers of `8dd8d739047fe557.3.0.bind` (`render.pack`, USUAL).
const WANTS: Wants = Wants {
    constants: &[],
    raw: &[],
    read: &[(0, 36), (1, 0), (1, 1)],
    written: &[(1, 2), (1, 4), (1, 6), (1, 3), (1, 5), (1, 7), (1, 8)],
    shifts: 11,
    table_1: Some(5),
};

static FAST: StandIn = StandIn::new("shader bin offsets", PROGRAM, WANTS);

static OURS: AtomicU64 = AtomicU64::new(0);
static THEIRS: AtomicU64 = AtomicU64::new(0);

fn refuses(program: &[u8]) -> Option<&'static str> {
    program.is_empty().then_some("shaders/programs/8dd8d739047fe557.fast.dxil was never compiled")
}

fn is_there() -> bool {
    static THERE: OnceLock<bool> = OnceLock::new();
    *THERE.get_or_init(|| {
        if !SHADER_BINS_FAST.wanted() {
            return false;
        }
        let why = refuses(PROGRAM);
        match why {
            Some(why) => SHADER_BINS_FAST.is_not(why),
            None => SHADER_BINS_FAST.is_there("CS_GenerateShaderBinOffsets runs our fast native stand-in"),
        }
        why.is_none()
    })
}

/// Whether `hash` is `CS_GenerateShaderBinOffsets` and our stand-in is on just now.
#[inline]
pub(super) fn of(hash: u64) -> bool {
    if hash != OFFSETS || !is_there() {
        return false;
    }
    if SHADER_BINS_FAST.works() {
        true
    } else {
        THEIRS.fetch_add(1, Relaxed);
        false
    }
}

/// Extra `b0, space0` words beyond `table_1` and `shifts` checked by [`StandIn::fits`].
fn words_ok(words: Option<&Words>) -> bool {
    let Some(words) = words else { return false };
    const EXPECTED: [(u32, Source); 5] = [
        (6, Source::Constant { slot: 2, dword: 0 }),
        (7, Source::Constant { slot: 2, dword: 1 }),
        (8, Source::Constant { slot: 2, dword: 2 }),
        (9, Source::Constant { slot: 2, dword: 3 }),
        (10, Source::FirstGroupX),
    ];
    EXPECTED.iter().all(|pair| words.from.contains(pair))
}

/// Verifies the four raw buffer views carry the exact `RawShifts` bit indices hardcoded in `8dd8d739047fe557.fast.compute.hlsl`:
/// `t0` (`t_meta`) = 15, `u0` (`u_totals`) = 14, `u1` (`u_args0`) = 13, `u2` (`u_args1`) = 12.
fn raw_shifts_ok(stage: &StagePlan) -> bool {
    let has_shift = |runs: &[Run], target: (u8, u32, u8)| {
        runs.iter().flat_map(|run| &run.views).any(|(_, v)| (v.slot, v.entry, v.shift_index) == target)
    };
    has_shift(&stage.srvs, (0, 36, 15))
        && has_shift(&stage.uavs, (1, 2, 14))
        && has_shift(&stage.uavs, (1, 4, 13))
        && has_shift(&stage.uavs, (1, 6, 12))
}

fn has_expected_words(plan: &Plan) -> bool {
    let [stage] = &plan.stages[..] else { return false };
    if plan.heap_views.is_some() || plan.system.is_some() || !stage.halves.is_empty() {
        return false;
    }
    let packed = |runs: &[Run]| {
        runs.iter().all(|run| run.count as usize == run.views.len() && run.views.iter().enumerate().all(|(i, (off, _))| *off == i as u32))
    };
    packed(&stage.srvs) && packed(&stage.uavs) && words_ok(stage.words.as_ref()) && raw_shifts_ok(stage)
}

/// Prewarms the stand-in PSO on the `AHEAD` prepare worker when `CS_GenerateShaderBinOffsets` is prepared.
pub(super) fn prewarm(device: &ID3D12Device, hash: u64, made: &Made) {
    if hash != OFFSETS || !is_there() || !has_expected_words(&made.plan) {
        return;
    }
    FAST.prewarm(device, made);
}

fn format_line(ours: u64, theirs: u64) -> Option<String> {
    (ours > 0).then(|| {
        format!(
            "shader bin offsets: {ours} passes with our program, {theirs} with the pack's (XIAOHU_NATIVE_FAST_SHADER_BINS=0: always)"
        )
    })
}

/// Summary line for the periodic report (`render/hooks.rs`).
pub(super) fn line() -> Option<String> {
    format_line(OURS.swap(0, Relaxed), THEIRS.swap(0, Relaxed))
}

impl Recorder {
    /// Right before the dispatch: swaps in our stand-in for `CS_GenerateShaderBinOffsets` (`8dd8d739047fe557`).
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], behind [`Recorder::arguments`] for the pipeline `made`.
    pub(super) unsafe fn shader_bins_by_hand(&mut self, list: &ID3D12GraphicsCommandList7, made: &Made) {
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
    fn words_check_requires_all_five_extra_words() {
        let full = Words {
            at: WordsAt::Constants { param: 0 },
            count: 12,
            from: vec![
                (5, Source::Table { slot: 1, packed: false }),
                (6, Source::Constant { slot: 2, dword: 0 }),
                (7, Source::Constant { slot: 2, dword: 1 }),
                (8, Source::Constant { slot: 2, dword: 2 }),
                (9, Source::Constant { slot: 2, dword: 3 }),
                (10, Source::FirstGroupX),
                (11, Source::RawShifts),
            ],
        };
        assert!(words_ok(Some(&full)));
        assert!(!words_ok(None));
        for drop_idx in 1..=5 {
            let mut missing = full.clone();
            missing.from.remove(drop_idx);
            assert!(!words_ok(Some(&missing)), "dropping word index {drop_idx} must fail");
        }
    }

    #[test]
    fn raw_shifts_check_requires_all_four_shift_indices() {
        use super::super::desc::Stage;
        use super::super::plan::TableView;
        let run = |views: &[(u8, u32, u8)]| Run {
            param: 0,
            count: views.len() as u32,
            views: views
                .iter()
                .enumerate()
                .map(|(n, &(slot, entry, shift_index))| (n as u32, TableView { shift_index, slot, entry, shape: 11 }))
                .collect(),
            is_half: vec![false; views.len()],
        };
        let stage = StagePlan {
            stage: Stage::Compute,
            words: None,
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_cbvs: Vec::new(),
            cbvs: Vec::new(),
            raw_srvs: Vec::new(),
            structures: Vec::new(),
            pool: None,
            srvs: vec![run(&[(0, 36, 15)])],
            uavs: vec![run(&[(1, 2, 14), (1, 4, 13), (1, 6, 12)])],
            samplers: Vec::new(),
            halves: Vec::new(),
            half_ranges: Vec::new(),
            halves_index: Default::default(),
        };
        assert!(raw_shifts_ok(&stage));
        let mut wrong_srv = stage.clone();
        wrong_srv.srvs[0].views[0].1.shift_index = 14;
        assert!(!raw_shifts_ok(&wrong_srv));
        for i in 0..3 {
            let mut wrong_uav = stage.clone();
            wrong_uav.uavs[0].views[i].1.shift_index = 0;
            assert!(!raw_shifts_ok(&wrong_uav), "uav index {i} mismatch must fail");
        }
    }

    #[test]
    fn nothing_stands_in_when_unasked() {
        if std::env::var_os("XIAOHU_NATIVE_FAST_SHADER_BINS").is_none() && std::env::var_os("XIAOHU_NATIVE_PC_PARTS").is_none() {
            assert!(!of(OFFSETS));
        }
        assert!(!of(0x570f_1473_f464_1b30));
        assert!(!of(0));
    }

    #[test]
    fn format_line_reports_counts_and_omits_zero() {
        assert_eq!(format_line(0, 0), None);
        assert_eq!(format_line(0, 12), None);
        let s = format_line(240, 12).unwrap();
        assert!(s.contains("240 passes with our program") && s.contains("12 with the pack's"), "{s}");
    }

    #[test]
    fn source_uses_typed_float4_views_and_clears_empty_offsets() {
        const SOURCE: &str = include_str!("../../shaders/programs/8dd8d739047fe557.fast.compute.hlsl");
        assert!(SOURCE.contains("Buffer<float4>") && SOURCE.contains("RWBuffer<float4>"));
        assert!(!SOURCE.contains("Buffer<uint>") && !SOURCE.contains("RWBuffer<uint>"));
        assert!(SOURCE.contains("WaveActiveBitOr"));
        assert!(SOURCE.contains("u_offsets0[bin_id] = asfloat(uint4(0u, 0u, 0u, 0u))"));
        assert!(SOURCE.contains("u_offsets0[bin_id] = asfloat(uint4(base0 + prefix0, 0u, 0u, 0u))"));
    }

    #[test]
    fn embedded_program_is_valid_dxbc() {
        assert!(
            PROGRAM.len() >= 28
                && PROGRAM.starts_with(b"DXBC")
                && u32::from_le_bytes(PROGRAM[24..28].try_into().unwrap()) as usize == PROGRAM.len()
        );
    }
}
