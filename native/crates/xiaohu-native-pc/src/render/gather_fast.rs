//! Stock-resolution `[WaveSize(32)]` active FinalGather_0/1 (`2dc364df`, `940c2635`) and 8x8 LDS TemporalResolve (`34fb51b8`)
//! at all drawn widths with ray tracing on (`XIAOHU_NATIVE_PC_GATHER_ACTIVE_FAST`, the part `gather_active_fast`, NVIDIA alone).
//!
//! At 1704x960 DLSS Quality (where `gather_quarter` stays off), the lean NVIDIA pack still executes the unoptimized translated DXIL
//! for `CS_FinalGather_0_1_1_0` (31 KB), `CS_FinalGather_1_1_1_0` (38 KB), and 8x4 `CS_ScreenProbes_TemporalResolve` on every active
//! frame. When `XIAOHU_NATIVE_GI_HALF_GATHER` (`FASTER_RAYS` default) is active, stock `34fb51b8` also performs up to 25 extra neighbor
//! texture loads per odd `(x+y)&1` pixel for samples already loaded by adjacent even threads.
//!
//! These three stand-ins preserve 100% stock pixel resolution and exact `Source::Halves` parity (`ud[1].w` in `GATHER0`/`MIXES`,
//! `ud[2].x` in `GATHER1`):
//! - `2dc364df5d3278b8.fast`: exits 4/8 idle groups on instruction #1 when `HALVES != 0`, collapses 3x probe/SH loops & 2x specular.
//! - `940c2635dc1312f4.fast`: same immediate 4/8 idle-group exit + collapsed 27-branch material switch & 3x probe/SH loops.
//! - `34fb51b8a0312e82.active.fast`: `[WaveSize(32)] [numthreads(8, 8, 1)]` (2 waves/group, `groups[1].div_ceil(2)`), dispatch-uniform
//!   `groupshared` LDS sharing for `HALVES != 0` (eliminating 75% of neighbor texture loads with zero divergent `WaveReadLaneAt`),
//!   `WaveReadLaneFirst`, rsqrt-free normal checks, direct octahedral normal write, and moving-interior 1-`SampleLevel` bilinear path.
//!
//! All three `.dxil` files beside the sources are 0-byte placeholders until compiled with `dxc`; while any is empty, the part refuses
//! cleanly and the pack's own shaders run. Yields cleanly to `gather_quarter` whenever quarter-rate gathering is active at `>= 2048w`.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

use super::gather_quarter::{GATHER0, GATHER0_WANTS, GATHER1, GATHER1_WANTS, fits_extra};
use super::gather_rest;
use super::pipelines::Made;
use super::plan::{Plan, Source};
use super::recorder::Recorder;
use super::stand_in::StandIn;
use crate::engine::parts::GATHER_ACTIVE_FAST;

const GATHER0_FAST_CODE: &[u8] = include_bytes!("../../shaders/programs/2dc364df5d3278b8.fast.dxil");
const GATHER1_FAST_CODE: &[u8] = include_bytes!("../../shaders/programs/940c2635dc1312f4.fast.dxil");
const MIX_ACTIVE_FAST_CODE: &[u8] = include_bytes!("../../shaders/programs/34fb51b8a0312e82.active.fast.dxil");

/// Word index of `Source::Halves` in each lean-pack pipeline (`ud[1].w` for `GATHER0`/`MIXES`, `ud[2].x` for `GATHER1`).
const GATHER0_HALVES_AT: u32 = 7;
const GATHER1_HALVES_AT: u32 = 8;
const MIX_HALVES_AT: u32 = 7;

static GATHER0_FAST: StandIn = StandIn::new("fast final gather (0)", GATHER0_FAST_CODE, GATHER0_WANTS);
static GATHER1_FAST: StandIn = StandIn::new("fast final gather (1)", GATHER1_FAST_CODE, GATHER1_WANTS);
static MIX_ACTIVE_FAST: StandIn = StandIn::new("fast active mixing (8x8 LDS)", MIX_ACTIVE_FAST_CODE, gather_rest::MIXING_WANTS);

static GATHER0_COUNT: AtomicU64 = AtomicU64::new(0);
static GATHER1_COUNT: AtomicU64 = AtomicU64::new(0);
static MIX_COUNT: AtomicU64 = AtomicU64::new(0);
static FELL_BACK: AtomicU64 = AtomicU64::new(0);

fn refuses(g0: &[u8], g1: &[u8], mix: &[u8], rays: bool, is_nvidias: bool, steady: bool) -> Option<&'static str> {
    if g0.is_empty() || g1.is_empty() || mix.is_empty() {
        Some("shaders/programs/{2dc364df5d3278b8,940c2635dc1312f4}.fast.dxil or 34fb51b8a0312e82.active.fast.dxil were never compiled")
    } else if !rays {
        Some("ray tracing is off, where our own estimate writes over diffuse GI")
    } else if !is_nvidias {
        Some("stock-resolution fast FinalGather and 34fb51b8 8x8 stand-ins are for NVIDIA packs alone")
    } else if steady {
        Some("XIAOHU_NATIVE_STEADY_INDIRECT_LIGHT or XIAOHU_NATIVE_STEADY_LEAVES is on, whose program is in the same place")
    } else {
        None
    }
}

fn is_there() -> bool {
    static THERE: OnceLock<bool> = OnceLock::new();
    *THERE.get_or_init(|| {
        if !GATHER_ACTIVE_FAST.wanted() {
            return false;
        }
        let why = refuses(
            GATHER0_FAST_CODE,
            GATHER1_FAST_CODE,
            MIX_ACTIVE_FAST_CODE,
            super::light::rays(),
            super::card::is_nvidias(),
            super::renewed::steady_is_on(),
        );
        match why {
            Some(why) => GATHER_ACTIVE_FAST.is_not(why),
            None => GATHER_ACTIVE_FAST.is_there("active FinalGather_0/1 and 34fb51b8 run stock-resolution [WaveSize(32)] stand-ins"),
        }
        why.is_none()
    })
}

fn known_gather(hash: u64) -> Option<&'static StandIn> {
    match hash {
        GATHER0 => Some(&GATHER0_FAST),
        GATHER1 => Some(&GATHER1_FAST),
        _ => None,
    }
}

/// Stand-in for stock-resolution active `CS_FinalGather_0/1` if enabled and compiled.
#[inline]
pub(super) fn gather_of(hash: u64) -> Option<&'static StandIn> {
    let ours = known_gather(hash)?;
    (is_there() && GATHER_ACTIVE_FAST.works() && !super::rr::raw()).then_some(ours)
}

/// Whether active `34fb51b8` should enter `mixes_fast`.
#[inline]
pub(super) fn mix_of(hash: u64) -> bool {
    hash == gather_rest::MIXES && is_there() && GATHER_ACTIVE_FAST.works() && !super::rr::raw()
}

fn has_halves(plan: &Plan, at: u32) -> bool {
    plan.stages
        .first()
        .and_then(|stage| stage.words.as_ref())
        .is_some_and(|words| words.from.contains(&(at, Source::Halves)))
}

fn fits_gather_fast(hash: u64, plan: &Plan) -> bool {
    let halves_at = if hash == GATHER0 { GATHER0_HALVES_AT } else { GATHER1_HALVES_AT };
    fits_extra(hash, plan) && has_halves(plan, halves_at)
}

fn fits_mix_fast(plan: &Plan) -> bool {
    has_halves(plan, MIX_HALVES_AT)
}

fn format_line(g0: u64, g1: u64, mix: u64, fell_back: u64) -> Option<String> {
    if g0 == 0 && g1 == 0 && mix == 0 && fell_back == 0 {
        return None;
    }
    Some(format!(
        "gather_active_fast: {g0} pass-0, {g1} pass-1, {mix} active 8x8 LDS, {fell_back} fell back"
    ))
}

/// Summary line for the regular report (`render/hooks.rs`).
pub(super) fn line() -> Option<String> {
    format_line(
        GATHER0_COUNT.swap(0, Relaxed),
        GATHER1_COUNT.swap(0, Relaxed),
        MIX_COUNT.swap(0, Relaxed),
        FELL_BACK.swap(0, Relaxed),
    )
}

impl Recorder {
    /// Replaces active `CS_FinalGather_0/1` with our stock-resolution `[WaveSize(32)]` stand-in.
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], behind [`Recorder::arguments`] for `made`, right before the dispatch.
    pub(super) unsafe fn gathers_fast(
        &mut self,
        list: &ID3D12GraphicsCommandList7,
        made: &Made,
        hash: u64,
        ours: &'static StandIn,
    ) {
        if !fits_gather_fast(hash, &made.plan) {
            FELL_BACK.fetch_add(1, Relaxed);
            return;
        }
        let device = &self.shared().device;
        // SAFETY: `list` is open behind `Recorder::arguments` with `made`'s root signature bound.
        if unsafe { ours.set(device, made, list) } {
            self.forget_pipeline();
            if hash == GATHER0 {
                GATHER0_COUNT.fetch_add(1, Relaxed);
            } else {
                GATHER1_COUNT.fetch_add(1, Relaxed);
            }
        } else {
            FELL_BACK.fetch_add(1, Relaxed);
        }
    }

    /// Replaces active `34fb51b8` with our stock-resolution 8x8 LDS stand-in, returning `true` iff the 8x8 PSO was bound
    /// (in which case the caller must dispatch `gather_quarter::dispatch_y(groups[1])`).
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], behind [`Recorder::arguments`] and right before the dispatch.
    pub(super) unsafe fn mixes_fast(
        &mut self,
        list: &ID3D12GraphicsCommandList7,
        made: &Made,
    ) -> bool {
        if !fits_mix_fast(&made.plan) {
            FELL_BACK.fetch_add(1, Relaxed);
            return false;
        }
        let device = &self.shared().device;
        // SAFETY: `list` is open behind `Recorder::arguments` with `made`'s root signature bound.
        if unsafe { MIX_ACTIVE_FAST.set(device, made, list) } {
            self.forget_pipeline();
            MIX_COUNT.fetch_add(1, Relaxed);
            true
        } else {
            FELL_BACK.fetch_add(1, Relaxed);
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::desc::Stage;
    use super::super::plan::{Run, StagePlan, TableCbv, TableRawSrv, TableView, Words, WordsAt};
    use super::super::stand_in::{Place, Wants, fits};
    use super::*;

    fn plan_for(wants: &Wants, hash: u64, halves_at: u32) -> Plan {
        let run = |views: &[Place]| Run {
            param: 0,
            count: views.len() as u32,
            views: views
                .iter()
                .enumerate()
                .map(|(n, &(slot, entry))| (n as u32, TableView { shift_index: 0xff, slot, entry, shape: 2 }))
                .collect(),
            is_half: vec![false; views.len()],
        };
        let mut from = vec![
            (5, Source::Table { slot: 1, packed: hash == GATHER1 }),
            (wants.shifts, Source::RawShifts),
            (halves_at, Source::Halves),
        ];
        if hash == GATHER0 || hash == GATHER1 {
            from.push((6, Source::FirstGroupX));
        }
        let stage = StagePlan {
            stage: Stage::Compute,
            words: Some(Words { at: WordsAt::Constants { param: 0 }, count: 12, from }),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_cbvs: Vec::new(),
            cbvs: wants.constants.iter().map(|&(slot, entry)| TableCbv { slot, entry, param: 1 }).collect(),
            raw_srvs: wants.raw.iter().map(|&(slot, entry)| TableRawSrv { shift_index: 0, slot, entry, max_bytes: 0, param: 2 }).collect(),
            structures: Vec::new(),
            pool: None,
            srvs: vec![run(wants.read)],
            uavs: vec![run(wants.written)],
            samplers: Vec::new(),
            halves: Vec::new(),
            half_ranges: Vec::new(),
            halves_index: Default::default(),
        };
        Plan {
            slot_entries: if hash == GATHER1 { vec![(1, 10)] } else { Vec::new() },
            slot_ranges: Vec::new(),
            slot_index: Default::default(),
            system: (hash == GATHER1).then_some(3),
            heap_views: None,
            stages: vec![stage],
            dwords: 0,
        }
    }

    #[test]
    fn refuses_when_uncompiled_rayless_non_nvidia_or_steady() {
        assert_eq!(refuses(b"DXBC", b"DXBC", b"DXBC", true, true, false), None);
        for (g0, g1, mix, rays, nv, steady) in [
            (&b""[..], &b"DXBC"[..], &b"DXBC"[..], true, true, false),
            (&b"DXBC"[..], &b""[..], &b"DXBC"[..], true, true, false),
            (&b"DXBC"[..], &b"DXBC"[..], &b""[..], true, true, false),
            (&b"DXBC"[..], &b"DXBC"[..], &b"DXBC"[..], false, true, false),
            (&b"DXBC"[..], &b"DXBC"[..], &b"DXBC"[..], true, false, false),
            (&b"DXBC"[..], &b"DXBC"[..], &b"DXBC"[..], true, true, true),
        ] {
            assert!(refuses(g0, g1, mix, rays, nv, steady).is_some());
        }
    }

    #[test]
    fn fits_guards_wants_and_halves_word_indices() {
        let p0 = plan_for(&GATHER0_WANTS, GATHER0, GATHER0_HALVES_AT);
        let p1 = plan_for(&GATHER1_WANTS, GATHER1, GATHER1_HALVES_AT);
        let pm = plan_for(&gather_rest::MIXING_WANTS, gather_rest::MIXES, MIX_HALVES_AT);
        assert_eq!(fits(&p0, &GATHER0_WANTS), Ok(()));
        assert_eq!(fits(&p1, &GATHER1_WANTS), Ok(()));
        assert_eq!(fits(&pm, &gather_rest::MIXING_WANTS), Ok(()));
        assert!(fits_gather_fast(GATHER0, &p0));
        assert!(fits_gather_fast(GATHER1, &p1));
        assert!(fits_mix_fast(&pm));

        let mut no_halves = pm.clone();
        no_halves.stages[0].words.as_mut().unwrap().from.retain(|(_, s)| *s != Source::Halves);
        assert!(!fits_mix_fast(&no_halves));
        assert!(!fits_gather_fast(GATHER0, &plan_for(&GATHER0_WANTS, GATHER0, 9)));
        assert!(!fits_gather_fast(GATHER1, &plan_for(&GATHER1_WANTS, GATHER1, 7)));
    }

    #[test]
    fn fast_sources_match_wants_and_barrier_invariants() {
        const SRC0: &str = include_str!("../../shaders/programs/2dc364df5d3278b8.fast.compute.hlsl");
        const SRC1: &str = include_str!("../../shaders/programs/940c2635dc1312f4.fast.compute.hlsl");
        const SRCM: &str = include_str!("../../shaders/programs/34fb51b8a0312e82.active.fast.compute.hlsl");
        for (src, stand_in, expected) in [(SRC0, &GATHER0_FAST, 18usize), (SRC1, &GATHER1_FAST, 23usize)] {
            let mut seen = 0usize;
            for line in src.lines() {
                let Some((_, after_reg)) = line.split_once(": register(t") else { continue };
                let Some((reg_s, after_space)) = after_reg.split_once(", space2);") else { continue };
                let reg: usize = reg_s.trim().parse().unwrap();
                let comment = after_space.split("//").nth(1).expect("binding comment").trim();
                let inner = comment.strip_prefix('(').unwrap().split(')').next().unwrap();
                let (slot_s, entry_s) = inner.split_once(',').unwrap();
                let place = (slot_s.trim().parse::<u8>().unwrap(), entry_s.trim().parse::<u32>().unwrap());
                assert_eq!(stand_in.reads(reg), Some(place), "t{reg}, space2 mismatch");
                seen += 1;
            }
            assert_eq!(seen, expected);
            assert!(src.contains("if (((pixX | pixY) & 1u) == 0u)"), "outHalfTex must guard even pixels");
            assert!(src.contains("(groupId & 4u) != 0u"), "missing immediate 4/8 idle-group exit for HALVES");
        }
        assert!(SRCM.contains("[WaveSize(32)]") && SRCM.contains("[numthreads(8, 8, 1)]"));
        assert!(SRCM.contains("GroupMemoryBarrierWithGroupSync()") && !SRCM.contains("WaveReadLaneAt"));
        let main_body = SRCM.split("void main(").nth(1).unwrap();
        let before_barrier = main_body.split("GroupMemoryBarrierWithGroupSync()").next().unwrap();
        assert!(!before_barrier.contains("return;"), "no early return before GroupMemoryBarrierWithGroupSync");
    }

    #[test]
    fn format_line_and_dxbc_checks() {
        assert_eq!(format_line(0, 0, 0, 0), None);
        assert_eq!(
            format_line(80, 80, 80, 0).as_deref(),
            Some("gather_active_fast: 80 pass-0, 80 pass-1, 80 active 8x8 LDS, 0 fell back")
        );
        for code in [GATHER0_FAST_CODE, GATHER1_FAST_CODE, MIX_ACTIVE_FAST_CODE] {
            assert!(
                code.is_empty()
                    || (code.len() >= 28
                        && code.starts_with(b"DXBC")
                        && u32::from_le_bytes(code[24..28].try_into().unwrap()) as usize == code.len())
            );
        }
    }
}
