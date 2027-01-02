//! Quarter-rate (2x2 = `(even, even)`) FinalGather + 8x8 bilateral wave-shared TemporalResolve at `>= 2048` drawn width with ray tracing on
//! (`XIAOHU_NATIVE_PC_GATHER_QUARTER=1`, off by itself; the part `gather_quarter`, NVIDIA alone).
//!
//! At 2560x1440 native DLAA, `(even, even)` shades `1280 x 720 = 921,600` pixels per active frame — 1.13x *more* samples than DLSS Quality
//! 1704x960 checkerboard's `817,920` pixels/frame — while halving `CS_FinalGather_0/1` work versus 1440p checkerboard (75% vs full) and
//! replacing the lean pack's unoptimized translated DXIL (`2dc364df` 31 KB, `940c2635` 38 KB) with hand-written `[WaveSize(32)]` collapses.
//!
//! All three active stand-ins (`GATHER0_QUARTER`, `GATHER1_QUARTER`, `MIX_ACTIVE`) warm in the background and engage atomically per frame via
//! `FRAME_STATE` only once all three are compiled, with drawn width `>= 2048`, ray tracing on, Ray Reconstruction off, not in a cutscene, and
//! without `YOUNG_LIGHT` or `STEADY_INDIRECT_LIGHT`. If a turn or Photo Mode holds `gather_quarter` off mid-frame between `FinalGather` and
//! `34fb51b8`, `MIX_ACTIVE` still finishes reconstructing that frame's quarter-rate gather output cleanly.
//!
//! On rested frames at `>= 2048` width (unless `REST_LEAN` is active), `MIX_RESTED` runs the 8x8 (2-wave) + 6-ring (`+-64 px`) rested resolve
//! (`34fb51b8a0312e82.quarter.rested.compute.hlsl`), which [`crate::engine::gather_rest`] queries via [`wide_fill_ready`] when `GATHER_WIDE_REST`
//! is enabled.
//!
//! All four `.dxil` files beside the sources are 0-byte placeholders until compiled with `dxc`; while any is empty, the part refuses cleanly and
//! nothing stands in.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::{AcqRel, Acquire, Relaxed}};

use windows::Win32::Graphics::Direct3D12::*;

use super::gather_rest;
use super::pipelines::Made;
use super::plan::{Plan, Source, Words};
use super::recorder::Recorder;
use super::stand_in::{Place, StandIn, Wants};
use crate::engine::parts::{GATHER_QUARTER, GATHER_WIDE_REST, REST_LEAN};

/// `CS_FinalGather_0_1_1_0`.
pub(super) const GATHER0: u64 = 0x2dc3_64df_5d32_78b8;
/// `CS_FinalGather_1_1_1_0` (SSS/translucent tile pass).
pub(super) const GATHER1: u64 = 0x940c_2635_dc13_12f4;

/// Minimum drawn width at which quarter-rate gathering engages (2560x1440 DLAA / 4K upscaled; keeps 1704x960 and 1080p untouched).
const MIN_WIDTH: u32 = 2048;

const GATHER0_CODE: &[u8] = include_bytes!("../../shaders/programs/2dc364df5d3278b8.quarter.dxil");
const GATHER1_CODE: &[u8] = include_bytes!("../../shaders/programs/940c2635dc1312f4.quarter.dxil");
const MIX_ACTIVE_CODE: &[u8] = include_bytes!("../../shaders/programs/34fb51b8a0312e82.quarter.active.dxil");
const MIX_RESTED_CODE: &[u8] = include_bytes!("../../shaders/programs/34fb51b8a0312e82.quarter.rested.dxil");

const CONSTANTS: &[Place] = &[(1, 18), (0, 123), (1, 17)];
const RAW: &[Place] = &[(0, 28), (0, 31), (0, 23), (1, 3)];
const WRITTEN: &[Place] = &[(1, 14), (1, 15), (1, 12), (1, 11), (1, 13), (1, 16)];

/// Word index of `Source::FirstGroupX` (`ud[1].z`) in both lean-pack FinalGather pipelines.
const FIRST_GROUP_X_AT: u32 = 6;
/// Word index of `Source::Table { slot: 1, .. }` (`ud[1].y`).
const TABLE_1_AT: u32 = 5;
/// Table 1 entry for `gbufSpecNormTex` loaded via `t_tables` (`t252, space1`) in `GATHER1`.
const GBUF_SPEC_NORM_SLOT: Place = (1, 10);

/// Bindings of `2dc364df5d3278b8` in the lean NVIDIA `render.pack`.
pub(super) const GATHER0_WANTS: Wants = Wants {
    constants: CONSTANTS,
    raw: RAW,
    read: &[
        (0, 35), (0, 33), (0, 100), (0, 79), (0, 86), (0, 94), (0, 46), (0, 48), (0, 52),
        (0, 56), (0, 58), (0, 92), (0, 107), (1, 0), (1, 1), (1, 5), (1, 8), (1, 10),
    ],
    written: WRITTEN,
    shifts: 8,
    table_1: Some(TABLE_1_AT),
};

/// Bindings of `940c2635dc1312f4` in the lean NVIDIA `render.pack`.
pub(super) const GATHER1_WANTS: Wants = Wants {
    constants: CONSTANTS,
    raw: RAW,
    read: &[
        (0, 35), (0, 33), (0, 51), (0, 100), (1, 4), (0, 79), (0, 86), (0, 94), (0, 12),
        (0, 46), (0, 48), (0, 52), (0, 56), (0, 58), (0, 70), (0, 78), (0, 92), (0, 95),
        (0, 107), (0, 113), (1, 0), (1, 1), (1, 5), (1, 8),
    ],
    written: WRITTEN,
    shifts: 7,
    table_1: Some(TABLE_1_AT),
};

static GATHER0_QUARTER: StandIn = StandIn::new("quarter-rate final gather (0)", GATHER0_CODE, GATHER0_WANTS);
static GATHER1_QUARTER: StandIn = StandIn::new("quarter-rate final gather (1)", GATHER1_CODE, GATHER1_WANTS);
static MIX_ACTIVE: StandIn = StandIn::new("quarter-rate active mixing (8x8)", MIX_ACTIVE_CODE, gather_rest::MIXING_WANTS);
static MIX_RESTED: StandIn = StandIn::new("quarter-rate rested mixing (8x8, 6-ring)", MIX_RESTED_CODE, gather_rest::MIXING_WANTS);

/// Packed per-frame decision: `((frame + 1) << 1) | u64::from(on)` (`0` = no frame yet).
static FRAME_STATE: AtomicU64 = AtomicU64::new(0);
/// Most recently observed drawn width (pixels), updated from `34fb51b8`'s `groups[0] * 8` or `settings::output()`.
static DRAWN_WIDTH: AtomicU32 = AtomicU32::new(0);

static GATHER0_COUNT: AtomicU64 = AtomicU64::new(0);
static GATHER1_COUNT: AtomicU64 = AtomicU64::new(0);
static MIX_ACTIVE_COUNT: AtomicU64 = AtomicU64::new(0);
static MIX_RESTED_COUNT: AtomicU64 = AtomicU64::new(0);
static FELL_BACK: AtomicU64 = AtomicU64::new(0);

/// Why the part is left out in this run, if so.
fn refuses(g0: &[u8], g1: &[u8], active: &[u8], rested: &[u8], rays: bool, is_nvidias: bool, steady: bool) -> Option<&'static str> {
    if g0.is_empty() || g1.is_empty() || active.is_empty() || rested.is_empty() {
        Some("shaders/programs/{2dc364df5d3278b8,940c2635dc1312f4}.quarter.dxil or 34fb51b8a0312e82.quarter.{active,rested}.dxil were never compiled")
    } else if !rays {
        Some("ray tracing is off, where our own estimate writes over diffuse GI")
    } else if !is_nvidias {
        Some("quarter-rate FinalGather and 34fb51b8 8x8 stand-ins are for NVIDIA packs alone")
    } else if steady {
        Some("XIAOHU_NATIVE_STEADY_INDIRECT_LIGHT or XIAOHU_NATIVE_STEADY_LEAVES is on, whose program is in the same place")
    } else {
        None
    }
}

/// Why the standalone 8x8 6-ring rested resolve (`MIX_RESTED`, all widths) is left out, if so.
fn rested_wide_refuses(rested: &[u8], rays: bool, is_nvidias: bool, steady: bool) -> Option<&'static str> {
    if rested.is_empty() {
        Some("shaders/programs/34fb51b8a0312e82.quarter.rested.dxil was never compiled")
    } else if !rays {
        Some("ray tracing is off, where our own estimate writes over diffuse GI")
    } else if !is_nvidias {
        Some("34fb51b8 8x8 6-ring rested stand-in is for NVIDIA packs alone")
    } else if steady {
        Some("XIAOHU_NATIVE_STEADY_INDIRECT_LIGHT or XIAOHU_NATIVE_STEADY_LEAVES is on, whose program is in the same place")
    } else {
        None
    }
}

fn is_there() -> bool {
    static THERE: OnceLock<bool> = OnceLock::new();
    *THERE.get_or_init(|| {
        if !GATHER_QUARTER.wanted() {
            return false;
        }
        let why = refuses(
            GATHER0_CODE,
            GATHER1_CODE,
            MIX_ACTIVE_CODE,
            MIX_RESTED_CODE,
            super::light::rays(),
            super::card::is_nvidias(),
            super::renewed::steady_is_on(),
        );
        match why {
            Some(why) => GATHER_QUARTER.is_not(why),
            None => GATHER_QUARTER.is_there("at >=2048w with rays, FinalGather_0/1 shade (even,even) and 34fb51b8 reconstructs 8x8 with 6-ring rest"),
        }
        why.is_none()
    })
}

/// Whether the 8x8 6-ring rested resolve (`MIX_RESTED`) is available at all drawn widths (via `GATHER_WIDE_REST` or `GATHER_QUARTER`).
fn rested_wide_is_there() -> bool {
    static THERE: OnceLock<bool> = OnceLock::new();
    *THERE.get_or_init(|| {
        if !GATHER_WIDE_REST.wanted() && !GATHER_QUARTER.wanted() {
            return false;
        }
        rested_wide_refuses(
            MIX_RESTED_CODE,
            super::light::rays(),
            super::card::is_nvidias(),
            super::renewed::steady_is_on(),
        )
        .is_none()
    })
}

fn known_gather(hash: u64) -> Option<&'static StandIn> {
    match hash {
        GATHER0 => Some(&GATHER0_QUARTER),
        GATHER1 => Some(&GATHER1_QUARTER),
        _ => None,
    }
}

/// Stand-in for `CS_FinalGather_0/1` if enabled and compiled.
#[inline]
pub(super) fn gather_of(hash: u64) -> Option<&'static StandIn> {
    let ours = known_gather(hash)?;
    (is_there() && GATHER_QUARTER.works()).then_some(ours)
}

/// Whether `34fb51b8` should enter `mixes_quarter`: handles both `GATHER_QUARTER` (active+rested at `>= 2048w`) and standalone
/// `GATHER_WIDE_REST` (8x8 6-ring rested resolve at all drawn widths, warmed on active frames).
#[inline]
pub(super) fn mix_of(hash: u64, frame: u64, rests: bool) -> bool {
    if hash != gather_rest::MIXES {
        return false;
    }
    if rested_wide_is_there() && (GATHER_WIDE_REST.on() || (is_there() && GATHER_QUARTER.works())) {
        return true;
    }
    is_there() && (GATHER_QUARTER.works() || (!rests && frame_was_quarter(frame)))
}

/// Halves the Y thread-group count of an 8x4 dispatch for our 8x8 stand-ins.
pub(super) const fn dispatch_y(groups_y: u32) -> u32 {
    groups_y.div_ceil(2)
}

/// Whether `width` meets the minimum drawn width (`>= 2048`) for quarter-rate gathering.
pub(super) const fn wide_enough(width: u32) -> bool {
    width >= MIN_WIDTH
}

/// Current drawn width: uses the width observed on `34fb51b8` if known, else falls back to settings + upscaler scale.
fn drawn_width() -> u32 {
    let seen = DRAWN_WIDTH.load(Relaxed);
    if seen > 0 {
        return seen;
    }
    let width = crate::settings::output().filter(|&(w, h)| w > 0 && h > 0).map_or(0, |(w, h)| {
        let part = super::upscaler::drawn_part();
        super::upscaler::size_of_part([w, h], f64::from(if part.is_finite() && part > 0.0 { part.min(1.0) } else { 1.0 }))[0]
    });
    if width > 0 {
        DRAWN_WIDTH.store(width, Relaxed);
    }
    width
}

fn pack_frame_state(frame: u64, on: bool) -> u64 {
    (frame.wrapping_add(1) << 1) | u64::from(on)
}

fn decode_frame_state(state: u64, frame: u64) -> Option<bool> {
    if state == 0 {
        return None;
    }
    let latched = (state >> 1).wrapping_sub(1);
    (frame.saturating_sub(latched) <= 1).then_some((state & 1) != 0)
}

/// Atomically decides or joins the quarter-rate decision for `frame`, ensuring `GATHER0`, `GATHER1`, and `MIX_ACTIVE` stay coherent even if `Present` increments `space.frames()` mid-frame.
fn latch_frame(cell: &AtomicU64, frame: u64, want: bool) -> bool {
    let cur = cell.load(Acquire);
    if let Some(on) = decode_frame_state(cur, frame) {
        return on;
    }
    let next = pack_frame_state(frame, want);
    match cell.compare_exchange(cur, next, AcqRel, Acquire) {
        Ok(_) => want,
        Err(other) => decode_frame_state(other, frame).unwrap_or(want),
    }
}

fn frame_was_quarter(frame: u64) -> bool {
    decode_frame_state(FRAME_STATE.load(Acquire), frame) == Some(true)
}

fn take_frame_quarter(cell: &AtomicU64, frame: u64) -> bool {
    decode_frame_state(cell.swap(0, AcqRel), frame) == Some(true)
}

fn all_active_ready() -> bool {
    GATHER0_QUARTER.is_there() && GATHER1_QUARTER.is_there() && MIX_ACTIVE.is_there()
}

/// Whether the 6-ring (`+-64 px`) 8x8 rested resolve stand-in is live (`engine/gather_rest.rs` uses this for `GATHER_WIDE_REST` at all widths).
pub(crate) fn wide_fill_ready() -> bool {
    rested_wide_is_there()
        && (GATHER_WIDE_REST.on() || (is_there() && GATHER_QUARTER.works() && wide_enough(drawn_width())))
        && MIX_RESTED.is_there()
        && !(REST_LEAN.is_in_place() && REST_LEAN.works())
}

fn has_word(words: Option<&Words>, at: u32, expected: Source) -> bool {
    words.is_some_and(|w| w.from.contains(&(at, expected)))
}

/// Extra plan invariants beyond [`StandIn`]'s [`Wants`] check: `FirstGroupX` at word 6, and for `GATHER1`
/// the system table (`t252, space1`), packed table-1 word, and `(1, 10)` heap slot (`gbufSpecNormTex`).
pub(super) fn fits_extra(hash: u64, plan: &Plan) -> bool {
    let [stage] = &plan.stages[..] else { return false };
    let words = stage.words.as_ref();
    if !has_word(words, FIRST_GROUP_X_AT, Source::FirstGroupX) {
        return false;
    }
    if hash == GATHER1 {
        return plan.system.is_some()
            && has_word(words, TABLE_1_AT, Source::Table { slot: 1, packed: true })
            && plan.slot_entries.contains(&GBUF_SPEC_NORM_SLOT);
    }
    true
}

fn format_line(g0: u64, g1: u64, active: u64, rested: u64, fell_back: u64, width: u32) -> Option<String> {
    if g0 == 0 && g1 == 0 && active == 0 && rested == 0 && fell_back == 0 {
        return None;
    }
    Some(format!(
        "gather_quarter ({width}w): {g0} pass-0, {g1} pass-1, {active} active 8x8, {rested} rested 8x8 (6-ring), {fell_back} fell back"
    ))
}

/// Summary line for the regular report (`render/hooks.rs`).
pub(super) fn line() -> Option<String> {
    format_line(
        GATHER0_COUNT.swap(0, Relaxed),
        GATHER1_COUNT.swap(0, Relaxed),
        MIX_ACTIVE_COUNT.swap(0, Relaxed),
        MIX_RESTED_COUNT.swap(0, Relaxed),
        FELL_BACK.swap(0, Relaxed),
        DRAWN_WIDTH.load(Relaxed),
    )
}

impl Recorder {
    /// Replaces `CS_FinalGather_0/1` with the quarter-rate `(even, even)` stand-in once all three active PSOs are compiled and drawn width `>= 2048`.
    /// Returns `true` iff the quarter-rate stand-in was bound.
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], behind [`Recorder::arguments`] for `made`, right before the dispatch.
    pub(super) unsafe fn gathers_quarter(
        &mut self,
        list: &ID3D12GraphicsCommandList7,
        made: &Made,
        hash: u64,
        frame: u64,
        ours: &'static StandIn,
    ) -> bool {
        if !fits_extra(hash, &made.plan) {
            FELL_BACK.fetch_add(1, Relaxed);
            return false;
        }
        let device = &self.shared().device;
        if !ours.is_there() {
            // Trigger background PSO build without binding until all three active stand-ins are ready.
            let _ = ours.of(device, made);
        }
        let eligible = all_active_ready()
            && wide_enough(drawn_width())
            && !super::rr::makes()
            && !crate::script_watch::cutscene_plays()
            && !super::young_light::of(gather_rest::MIXES)
            && !super::probes_shine::of(gather_rest::MIXES);
        if !latch_frame(&FRAME_STATE, frame, eligible) {
            return false;
        }
        // SAFETY: `list` is open behind `Recorder::arguments` with `made`'s root signature bound.
        if unsafe { ours.set(device, made, list) } {
            self.forget_pipeline();
            if hash == GATHER0 {
                GATHER0_COUNT.fetch_add(1, Relaxed);
            } else {
                GATHER1_COUNT.fetch_add(1, Relaxed);
            }
            true
        } else {
            FELL_BACK.fetch_add(1, Relaxed);
            false
        }
    }

    /// Replaces `34fb51b8` (active or rested) with our 8x8 stand-in, returning `true` iff the 8x8 PSO was bound
    /// (in which case the caller must dispatch `dispatch_y(groups[1])`).
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], behind [`Recorder::arguments`] and right before the dispatch.
    pub(super) unsafe fn mixes_quarter(
        &mut self,
        list: &ID3D12GraphicsCommandList7,
        made: &Made,
        frame: u64,
        groups_x: u32,
        rests: bool,
    ) -> bool {
        let width = groups_x.saturating_mul(8);
        if width > 0 {
            DRAWN_WIDTH.store(width, Relaxed);
        }
        let device = &self.shared().device;
        if rests {
            if REST_LEAN.is_in_place() && REST_LEAN.works() {
                return false;
            }
            let allow_rested = rested_wide_is_there()
                && (GATHER_WIDE_REST.on() || (is_there() && GATHER_QUARTER.works() && wide_enough(width)));
            if !allow_rested {
                return false;
            }
            // SAFETY: `list` is open behind `Recorder::arguments` with `made`'s root signature bound.
            if unsafe { MIX_RESTED.set(device, made, list) } {
                self.forget_pipeline();
                MIX_RESTED_COUNT.fetch_add(1, Relaxed);
                return true;
            }
            FELL_BACK.fetch_add(1, Relaxed);
            return false;
        }

        // Warm `MIX_RESTED` (at all widths when `GATHER_WIDE_REST` is on) and `MIX_ACTIVE` (when `GATHER_QUARTER` is on)
        // in the background on active frames (same root signature) so `wide_fill_ready()` and `all_active_ready()`
        // become true without waiting for a prior rested frame.
        if rested_wide_is_there() && !MIX_RESTED.is_there() {
            let _ = MIX_RESTED.of(device, made);
        }
        if is_there() && !MIX_ACTIVE.is_there() {
            let _ = MIX_ACTIVE.of(device, made);
        }
        if !is_there() || !take_frame_quarter(&FRAME_STATE, frame) {
            return false;
        }
        // SAFETY: `list` is open behind `Recorder::arguments` with `made`'s root signature bound.
        if unsafe { MIX_ACTIVE.set(device, made, list) } {
            self.forget_pipeline();
            MIX_ACTIVE_COUNT.fetch_add(1, Relaxed);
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
    use super::super::plan::{Run, StagePlan, TableCbv, TableRawSrv, TableView, WordsAt};
    use super::super::stand_in::fits;
    use super::*;

    fn plan_for(wants: &Wants, hash: u64) -> Plan {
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
        let packed = hash == GATHER1;
        let stage = StagePlan {
            stage: Stage::Compute,
            words: Some(Words {
                at: WordsAt::Constants { param: 0 },
                count: 12,
                from: vec![
                    (TABLE_1_AT, Source::Table { slot: 1, packed }),
                    (FIRST_GROUP_X_AT, Source::FirstGroupX),
                    (wants.shifts, Source::RawShifts),
                ],
            }),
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
            slot_entries: if hash == GATHER1 { vec![GBUF_SPEC_NORM_SLOT] } else { Vec::new() },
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
        assert_eq!(refuses(b"DXBC", b"DXBC", b"DXBC", b"DXBC", true, true, false), None);
        for (g0, g1, a, r, rays, nv, steady) in [
            (&b""[..], &b"DXBC"[..], &b"DXBC"[..], &b"DXBC"[..], true, true, false),
            (&b"DXBC"[..], &b""[..], &b"DXBC"[..], &b"DXBC"[..], true, true, false),
            (&b"DXBC"[..], &b"DXBC"[..], &b""[..], &b"DXBC"[..], true, true, false),
            (&b"DXBC"[..], &b"DXBC"[..], &b"DXBC"[..], &b""[..], true, true, false),
            (&b"DXBC"[..], &b"DXBC"[..], &b"DXBC"[..], &b"DXBC"[..], false, true, false),
            (&b"DXBC"[..], &b"DXBC"[..], &b"DXBC"[..], &b"DXBC"[..], true, false, false),
            (&b"DXBC"[..], &b"DXBC"[..], &b"DXBC"[..], &b"DXBC"[..], true, true, true),
        ] {
            assert!(refuses(g0, g1, a, r, rays, nv, steady).is_some());
        }
        assert_eq!(rested_wide_refuses(b"DXBC", true, true, false), None);
        for (r, rays, nv, steady) in [
            (&b""[..], true, true, false),
            (&b"DXBC"[..], false, true, false),
            (&b"DXBC"[..], true, false, false),
            (&b"DXBC"[..], true, true, true),
        ] {
            assert!(rested_wide_refuses(r, rays, nv, steady).is_some());
        }
    }

    #[test]
    fn width_threshold_and_dispatch_y_behave_as_expected() {
        assert!(!wide_enough(0) && !wide_enough(1488) && !wide_enough(1704) && !wide_enough(1920) && !wide_enough(2047));
        assert!(wide_enough(2048) && wide_enough(2560) && wide_enough(3440) && wide_enough(3840));
        assert_eq!([0, 1, 2, 3, 240, 360, 540].map(dispatch_y), [0, 1, 1, 2, 120, 180, 270]);
    }

    #[test]
    fn frame_latch_keeps_gather_and_mix_coherent_within_a_frame() {
        let cell = AtomicU64::new(0);
        assert_eq!(decode_frame_state(cell.load(Relaxed), 0), None);
        // First caller in frame 10 latches `true`; second caller joins `true` even if `want` flipped or `Present` bumped `space.frames()` to 11.
        assert!(latch_frame(&cell, 10, true));
        assert!(latch_frame(&cell, 10, false));
        assert!(latch_frame(&cell, 11, false));
        assert_eq!(decode_frame_state(cell.load(Relaxed), 10), Some(true));
        assert_eq!(decode_frame_state(cell.load(Relaxed), 11), Some(true));
        assert_eq!(decode_frame_state(cell.load(Relaxed), 12), None);
        // Consuming at `34fb51b8` (even after `Present` bumped 10 -> 11) succeeds and clears the latch for the next frame.
        assert!(take_frame_quarter(&cell, 11));
        assert_eq!(cell.load(Relaxed), 0);
        assert!(!latch_frame(&cell, 11, false));
        assert!(!latch_frame(&cell, 11, true));
        assert!(!take_frame_quarter(&cell, 11));
    }

    #[test]
    fn fits_and_fits_extra_guard_every_binding_invariant() {
        let p0 = plan_for(&GATHER0_WANTS, GATHER0);
        let p1 = plan_for(&GATHER1_WANTS, GATHER1);
        assert_eq!(fits(&p0, &GATHER0_WANTS), Ok(()));
        assert_eq!(fits(&p1, &GATHER1_WANTS), Ok(()));
        assert!(fits_extra(GATHER0, &p0));
        assert!(fits_extra(GATHER1, &p1));

        let mut bad0 = p0.clone();
        bad0.stages[0].words.as_mut().unwrap().from.retain(|(_, s)| *s != Source::FirstGroupX);
        assert!(!fits_extra(GATHER0, &bad0));

        let mut no_sys = p1.clone();
        no_sys.system = None;
        assert!(!fits_extra(GATHER1, &no_sys));

        let mut unpacked = p1.clone();
        unpacked.stages[0].words.as_mut().unwrap().from[0].1 = Source::Table { slot: 1, packed: false };
        assert!(!fits_extra(GATHER1, &unpacked));

        let mut no_slot = p1.clone();
        no_slot.slot_entries.clear();
        assert!(!fits_extra(GATHER1, &no_slot));
    }

    #[test]
    fn gather_source_registers_match_wants_lists() {
        const SRC0: &str = include_str!("../../shaders/programs/2dc364df5d3278b8.quarter.compute.hlsl");
        const SRC1: &str = include_str!("../../shaders/programs/940c2635dc1312f4.quarter.compute.hlsl");
        for (src, stand_in, expected) in [(SRC0, &GATHER0_QUARTER, 18usize), (SRC1, &GATHER1_QUARTER, 23usize)] {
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
            assert!(src.contains("if (sub >= 2u)"), "missing quarter-rate group exit");
        }
    }

    #[test]
    fn mix_sources_declare_8x8_wave32_and_expected_features() {
        const ACTIVE_SRC: &str = include_str!("../../shaders/programs/34fb51b8a0312e82.quarter.active.compute.hlsl");
        const RESTED_SRC: &str = include_str!("../../shaders/programs/34fb51b8a0312e82.quarter.rested.compute.hlsl");
        for src in [ACTIVE_SRC, RESTED_SRC] {
            assert!(src.contains("[WaveSize(32)]") && src.contains("[numthreads(8, 8, 1)]"));
            for reg in ["register(b128, space1)", "register(b131, space1)", "register(t128, space1)", "register(t252, space1)", "register(u7, space2)"] {
                assert!(src.contains(reg), "missing {reg}");
            }
        }
        assert!(ACTIVE_SRC.contains("WaveReadLaneAt") && ACTIVE_SRC.contains("light_round_quarter") && ACTIVE_SRC.contains("SampleLevel(s1, sampleUV"));
        assert!(
            RESTED_SRC.contains("#define INNER_RINGS 5")
                && RESTED_SRC.contains("#define OUTER_RINGS 2")
                && RESTED_SRC.contains("SameSurfaceNote")
                && RESTED_SRC.contains("APART_WIDE_PLANAR")
                && RESTED_SRC.contains("ALIKE_WIDE_SQ")
                && RESTED_SRC.contains("OuterScale")
                && RESTED_SRC.contains("group.y >> 1")
                && !RESTED_SRC.contains("group.y >> 2")
        );
    }

    #[test]
    fn format_line_reports_counts_and_omits_zero() {
        assert_eq!(format_line(0, 0, 0, 0, 0, 2560), None);
        assert_eq!(
            format_line(280, 280, 280, 20, 0, 2560).as_deref(),
            Some("gather_quarter (2560w): 280 pass-0, 280 pass-1, 280 active 8x8, 20 rested 8x8 (6-ring), 0 fell back")
        );
    }

    /// (Empty until compiled with `dxc`.)
    #[test]
    fn our_programs_are_dxbc_or_empty() {
        for code in [GATHER0_CODE, GATHER1_CODE, MIX_ACTIVE_CODE, MIX_RESTED_CODE] {
            assert!(
                code.is_empty()
                    || (code.len() >= 28
                        && code.starts_with(b"DXBC")
                        && u32::from_le_bytes(code[24..28].try_into().unwrap()) as usize == code.len())
            );
        }
    }
}
