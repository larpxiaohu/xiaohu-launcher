//! With ray tracing on, leaves out hit-shading (`CS_RaytracingResolve`, `CS_DummyResolve`) and shader-bin
//! sorting dispatches whose inputs or outputs belong to passes that are already resting in this frame
//! (`XIAOHU_NATIVE_PC_RESTED_HIT_BINS=1`; off by itself until measured).
//!
//! Verified against recorded ray-traced frames:
//!
//! 1. **Screen probes (`0x2d40` = 362 * 32 bytes)** while [`super::gather_rest::rests`] is latched for the
//!    frame: `gather_rest` already omits `CS_ScreenProbes_TraceRays`, `CS_ScreenProbes_GenerateShaderBins`,
//!    `CS_ScreenProbe_RayMiss`, `CS_ScreenProbes_Inject`, and `CS_FinalGather_*`, yet with rays on the title
//!    still dispatches `CS_ClearShaderBins` (`u0.1`, 257 groups), `CS_GenerateShaderBinOffsets` (`u1.4`, 257
//!    groups), `CS_ClearShaderBinCoordCounts` (257 groups), and 105-180 indirect `CS_RaytracingResolve` /
//!    `CS_DummyResolve` calls targeting the `0x2d40` indirect-argument buffer. All of them are left out once
//!    the `0x2d40` buffer address is observed.
//! 2. **Alpha GI volume (`0x2d20` = 361 * 32 bytes)** while [`super::alpha_gi_rest::rests_in`] is latched
//!    for the frame (with `ALPHA_GI_RAYS` active): `alpha_gi_rest` already omits `CS_GatherAlphaVBuffer_WithFar`,
//!    `CS_Alpha_GenerateShaderBins`, and `CS_ShadeAlpha`, yet the title still dispatches Alpha GI's
//!    `CS_ClearShaderBins`, `CS_GenerateShaderBinOffsets`, `CS_ClearShaderBinCoordCounts`, and 71 indirect
//!    `CS_RaytracingResolve` / `CS_DummyResolve` calls. The Alpha GI `0x2d20` buffer address is learned on
//!    traced frames from the `CS_GenerateShaderBinOffsets` (`u1.4`) immediately preceding
//!    `CS_ClearShaderBinCoordCounts` -> `CS_Alpha_GenerateShaderBins`, keeping Primary Cache and Irradiance
//!    Cache `0x2d20` tables strictly untouched. If a buffer reallocation ever hands Alpha GI's old `0x2d20`
//!    address to Primary or Irradiance Cache, observing a non-`CS_Alpha_GenerateShaderBins` consumer behind
//!    that `0x2d20` offset pass clears the stale `ALPHA_BASE` immediately so those caches can never alias.
//! 3. **Opaque reflections (`0x2d60` = 363 * 32 bytes, phase `lighting` = `Some(1)`)** while
//!    [`super::mirror_rest::rests`] is latched for the frame: `mirror_rest` runs `CS_Tiling_Generate_Opaque`
//!    as `[1, 1, 1]` and replaces `CS_TemporalResolve2_Opaque` with `71883e40.rested`, which never reads this
//!    frame's pre-resolve reflection radiance texture (`tex269`). Opaque's 210-218 indirect
//!    `CS_RaytracingResolve` / `CS_DummyResolve` dispatches targeting `u1.4` / `u1.6` (`0x2d60`) in phase
//!    `lighting` are left out; opaque's shader-bin clears and offsets stay intact for `CS_RayMiss` and
//!    `CS_ResolveScreenSpace`. Alpha and water reflections reuse the same `0x2d60` buffer addresses in phase
//!    `scene, water` (`Some(11)`) and are never touched because both learning and skipping require
//!    `phase == Some(LIGHTING_PHASE)`.
//!
//! Reads `gather_rest::rests()` and `mirror_rest::rests()` directly (in lockstep with `recorder.rs`, never
//! via a `space.frames()` latch that can lag behind `Present` across overlapping frames), and queries
//! `alpha_gi_rest::rests_in(frame)` only for Alpha GI's own learned `0x2d20` table so early-frame resolves
//! never poison `alpha_gi_rest`'s per-frame latch.
use std::sync::atomic::{AtomicU64, Ordering::*};

use super::alpha_gi_rest;
use super::gather_rest;
use super::light;
use super::mirror_rest;
use super::rayless_refl;
use crate::engine::parts::RESTED_HIT_BINS;

/// Render phase ID for `lighting` (covers both halves of `light_halves`, never `scene, water` = 11).
const LIGHTING_PHASE: u32 = 1;
/// Indirect-argument buffer size for reflections: 363 programs * 32 bytes (`0x2d60`).
const REFL_BINS: u64 = 363 * 32;
/// `CS_DummyResolve` program title (three variants across resolve chains).
const DUMMY_RESOLVE: &str = "CS_DummyResolve";
/// `CS_Alpha_GenerateShaderBins` program title (marks Alpha GI's `0x2d20` chain on traced frames).
const ALPHA_SORTER: &str = "CS_Alpha_GenerateShaderBins";
/// Where `CS_ClearShaderBins` binds the second reflection indirect-arguments buffer (`u0.3`).
pub(super) const CLEAR_DISPATCHES_SECOND: (u8, u32) = (0, 3);
/// Where `CS_GenerateShaderBinOffsets` binds the second reflection indirect-arguments buffer (`u1.6`).
pub(super) const DISPATCHES_SECOND: (u8, u32) = (1, 6);

/// Which category of rested hit-shading or bin-sorting work was left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    ProbeBins,
    ProbeResolves,
    AlphaBins,
    AlphaResolves,
    OpaqueBins,
    OpaqueResolves,
}

impl Kind {
    pub(super) const fn reason(self) -> &'static str {
        match self {
            Self::ProbeBins => "LEFT OUT (rested screen-probe shader bins)",
            Self::ProbeResolves => "LEFT OUT (rested screen-probe hit shading)",
            Self::AlphaBins => "LEFT OUT (rested alpha GI shader bins)",
            Self::AlphaResolves => "LEFT OUT (rested alpha GI hit shading)",
            Self::OpaqueBins => "LEFT OUT (rested opaque reflection shader bins)",
            Self::OpaqueResolves => "LEFT OUT (rested opaque reflection hit shading)",
        }
    }
}

/// Latched per-frame resting flags across all recording threads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct State {
    probe: bool,
    alpha: bool,
    opaque: bool,
}

impl State {
    #[cfg(test)]
    const NONE: Self = Self { probe: false, alpha: false, opaque: false };
}

/// Per-recorder list state tracking consecutive bin-sort dispatches within one command list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ListState {
    /// Previous dispatch on this list was a skipped `CS_GenerateShaderBinOffsets` (`ProbeBins` or `AlphaBins`).
    skip_clear_counts: Option<Kind>,
    /// Title address of the most recent non-skipped `0x2d20` `CS_GenerateShaderBinOffsets`, awaiting `CS_Alpha_GenerateShaderBins`.
    pending_alpha_base: u64,
}

impl ListState {
    #[inline]
    pub(super) fn reset(&mut self) {
        self.skip_clear_counts = None;
        self.pending_alpha_base = 0;
    }

    /// Consumes the pending `CS_ClearShaderBinCoordCounts` skip flag at the start of a dispatch.
    #[inline]
    pub(super) fn take_skip_clear(&mut self) -> Option<Kind> {
        self.skip_clear_counts.take()
    }

    /// Clears pending Alpha GI bin-offset association when an unrelated dispatch intervenes.
    #[inline]
    pub(super) fn clear_pending_alpha(&mut self) {
        self.pending_alpha_base = 0;
    }
}

/// Title address of screen probes' `0x2d40` indirect-argument buffer (`0`: unknown).
static PROBE_BASE: AtomicU64 = AtomicU64::new(0);
/// Title address of Alpha GI's `0x2d20` indirect-argument buffer (`0`: unknown).
static ALPHA_BASE: AtomicU64 = AtomicU64::new(0);
/// Title addresses of opaque reflections' two `0x2d60` indirect-argument buffers in `lighting` (`0`: unknown).
static OPAQUE_BASES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Counts of left-out dispatches since the last log line, indexed by `Kind as usize`.
static LEFT_OUT: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// Whether this part is active now. Asks the part first so off costs one relaxed atomic load.
#[inline]
pub(super) fn active() -> bool {
    chosen(|| RESTED_HIT_BINS.on(), light::rays)
}

fn chosen(wanted: impl FnOnce() -> bool, rays: impl FnOnce() -> bool) -> bool {
    wanted() && rays()
}

/// Clears learned buffer addresses when the part is held off so reallocations across turns or loads cannot alias.
#[inline]
pub(super) fn clear_bases() {
    if !RESTED_HIT_BINS.is_in_place() {
        return;
    }
    if PROBE_BASE.load(Relaxed) != 0 {
        PROBE_BASE.store(0, Release);
    }
    if ALPHA_BASE.load(Relaxed) != 0 {
        ALPHA_BASE.store(0, Release);
    }
    if OPAQUE_BASES[0].load(Relaxed) != 0 {
        OPAQUE_BASES[0].store(0, Release);
    }
    if OPAQUE_BASES[1].load(Relaxed) != 0 {
        OPAQUE_BASES[1].store(0, Release);
    }
}

/// Updates opaque reflection indirect-argument bases while keeping `slots[1]` intact on single-buffer calls
/// whose primary buffer address has not moved.
fn update_opaque_bases(slots: &[AtomicU64; 2], addr: u64, second: Option<(u64, u64)>) {
    let prev0 = slots[0].swap(addr, AcqRel);
    if let Some((second_addr, _)) = second.filter(|&(a, b)| a != 0 && b == REFL_BINS) {
        slots[1].store(second_addr, Release);
    } else if prev0 != 0 && prev0 != addr {
        slots[1].store(0, Release);
    }
}

#[inline]
fn in_range(addr: u64, base: u64, len: u64) -> bool {
    base != 0 && addr >= base && addr.wrapping_sub(base) < len
}

#[inline]
fn is_resolve(title: &str) -> bool {
    title == light::SHADES_HITS || title == DUMMY_RESOLVE
}

/// Clears `slot` back to `0` if it still holds `pending`, preventing a reallocated Primary or Irradiance
/// Cache `0x2d20` table from aliasing a stale Alpha GI base address.
#[inline]
fn clear_stale_alpha_base(pending: u64, slot: &AtomicU64) {
    if pending != 0 {
        let _ = slot.compare_exchange(pending, 0, AcqRel, Acquire);
    }
}

fn classify_resolve(
    state: State,
    phase: Option<u32>,
    addr: u64,
    probe_base: u64,
    alpha_base: u64,
    opaque_bases: [u64; 2],
) -> Option<Kind> {
    if state.probe && in_range(addr, probe_base, rayless_refl::PROBES_BINS) {
        return Some(Kind::ProbeResolves);
    }
    if state.alpha && in_range(addr, alpha_base, light::ONLY_HITS) {
        return Some(Kind::AlphaResolves);
    }
    if state.opaque
        && phase == Some(LIGHTING_PHASE)
        && (in_range(addr, opaque_bases[0], REFL_BINS) || in_range(addr, opaque_bases[1], REFL_BINS))
    {
        return Some(Kind::OpaqueResolves);
    }
    None
}

/// Fast pre-`arguments` check in `Recorder::dispatch` for indirect hit-shading resolves and `CS_Alpha_GenerateShaderBins`.
/// Also commits a pending traced `0x2d20` base to [`ALPHA_BASE`] when `CS_Alpha_GenerateShaderBins` runs,
/// and clears any stale [`ALPHA_BASE`] if another `0x2d20` chain (Primary or Irradiance Cache) reuses that address.
#[inline]
pub(super) fn early_skip(
    list: &mut ListState,
    frame: u64,
    phase: Option<u32>,
    title: &str,
    indirect_title_addr: Option<u64>,
) -> Option<Kind> {
    if title == ALPHA_SORTER {
        let pending = std::mem::take(&mut list.pending_alpha_base);
        if pending != 0 {
            ALPHA_BASE.store(pending, Release);
        }
        if ALPHA_BASE.load(Acquire) != 0 && alpha_gi_rest::rests_in(frame) {
            return Some(Kind::AlphaBins);
        }
        return None;
    }
    if title != rayless_refl::BIN_EMPTIES && title != rayless_refl::BIN_OFFSETS {
        let pending = std::mem::take(&mut list.pending_alpha_base);
        clear_stale_alpha_base(pending, &ALPHA_BASE);
    }
    let addr = indirect_title_addr?;
    if !is_resolve(title) {
        return None;
    }
    let probe_base = PROBE_BASE.load(Acquire);
    let alpha_base = ALPHA_BASE.load(Acquire);
    let opaque_bases = [OPAQUE_BASES[0].load(Acquire), OPAQUE_BASES[1].load(Acquire)];
    let state = State {
        probe: in_range(addr, probe_base, rayless_refl::PROBES_BINS) && gather_rest::rests(),
        alpha: in_range(addr, alpha_base, light::ONLY_HITS) && alpha_gi_rest::rests_in(frame),
        opaque: phase == Some(LIGHTING_PHASE)
            && (in_range(addr, opaque_bases[0], REFL_BINS) || in_range(addr, opaque_bases[1], REFL_BINS))
            && mirror_rest::rests(),
    };
    classify_resolve(state, phase, addr, probe_base, alpha_base, opaque_bases)
}

/// Learns shader-bin indirect-argument buffer addresses and returns whether a bin-clear/offset/count-clear
/// dispatch can be left out on a rested frame. Called behind `arguments` and `emit_said`.
pub(super) fn sort_dispatch(
    list: &mut ListState,
    frame: u64,
    phase: Option<u32>,
    title: &str,
    prev_skip_clear: Option<Kind>,
    first: Option<(u64, u64)>,
    second: Option<(u64, u64)>,
) -> Option<Kind> {
    if title == rayless_refl::BIN_EMPTIES {
        return prev_skip_clear;
    }
    if title != rayless_refl::CLEARS_BINS && title != rayless_refl::BIN_OFFSETS {
        return None;
    }
    let (addr, bytes) = first?;
    if addr == 0 {
        return None;
    }
    let is_offsets = title == rayless_refl::BIN_OFFSETS;
    if bytes == rayless_refl::PROBES_BINS {
        PROBE_BASE.store(addr, Release);
        if gather_rest::rests() {
            if is_offsets {
                list.skip_clear_counts = Some(Kind::ProbeBins);
            }
            return Some(Kind::ProbeBins);
        }
        return None;
    }
    if bytes == light::ONLY_HITS {
        let alpha_base = ALPHA_BASE.load(Acquire);
        if alpha_base != 0 && addr == alpha_base && alpha_gi_rest::rests_in(frame) {
            if is_offsets {
                list.skip_clear_counts = Some(Kind::AlphaBins);
            }
            return Some(Kind::AlphaBins);
        }
        if is_offsets {
            list.pending_alpha_base = addr;
        }
        return None;
    }
    if bytes == REFL_BINS && phase == Some(LIGHTING_PHASE) {
        let already_known = OPAQUE_BASES[0].load(Acquire) != 0;
        update_opaque_bases(&OPAQUE_BASES, addr, second);
        if is_offsets && already_known && mirror_rest::rests() && mirror_rest::dead_active() {
            list.skip_clear_counts = Some(Kind::OpaqueBins);
            return Some(Kind::OpaqueBins);
        }
    }
    None
}

/// Records one left-out dispatch of `kind`.
#[inline]
pub(super) fn counts(kind: Kind) {
    LEFT_OUT[kind as usize].fetch_add(1, Relaxed);
}

/// For the periodic log: counts since the last line, or `None` when nothing was left out.
pub(super) fn line() -> Option<String> {
    said([0, 1, 2, 3, 4, 5].map(|i| LEFT_OUT[i].swap(0, Relaxed)))
}

fn said([probe_bins, probe_resolves, alpha_bins, alpha_resolves, opaque_bins, opaque_resolves]: [u64; 6]) -> Option<String> {
    let total = probe_bins + probe_resolves + alpha_bins + alpha_resolves + opaque_bins + opaque_resolves;
    (total > 0).then(|| {
        format!(
            "rested ray hit shading and bins: {total} dispatches left out ({probe_resolves} probe resolves, {probe_bins} probe bins, {alpha_resolves} alpha resolves, {alpha_bins} alpha bins, {opaque_resolves} opaque resolves, {opaque_bins} opaque bins; XIAOHU_NATIVE_PC_RESTED_HIT_BINS=0: not)"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_only_when_wanted_and_with_rays() {
        assert!(chosen(|| true, || true));
        assert!(!chosen(|| true, || false), "rayless stays on rayless_refl/hits_rest");
        assert!(!chosen(|| false, || unreachable!("off asks nothing of rays")));
    }

    #[test]
    fn opaque_bases_keep_second_slot_on_single_buffer_calls_and_reset_on_reallocation() {
        let slots = [AtomicU64::new(0), AtomicU64::new(0)];
        update_opaque_bases(&slots, 0x171ff_2fc0, Some((0x171ff_5d20, REFL_BINS)));
        assert_eq!([slots[0].load(Acquire), slots[1].load(Acquire)], [0x171ff_2fc0, 0x171ff_5d20]);
        // Single-buffer clear on the same primary base preserves the second table base.
        update_opaque_bases(&slots, 0x171ff_2fc0, None);
        assert_eq!([slots[0].load(Acquire), slots[1].load(Acquire)], [0x171ff_2fc0, 0x171ff_5d20]);
        // Moving the primary base without a second table clears the stale second base.
        update_opaque_bases(&slots, 0x18200_0000, None);
        assert_eq!([slots[0].load(Acquire), slots[1].load(Acquire)], [0x18200_0000, 0]);
    }

    #[test]
    fn classify_resolve_separates_probes_alpha_opaque_and_scene_water() {
        let probe = 0x16fff_c7a0u64;
        let alpha = 0x16fec_2d40u64;
        let primary = 0x16fea_0000u64;
        let opaque = [0x171ff_2fc0u64, 0x171ff_5d20u64];
        let all = State { probe: true, alpha: true, opaque: true };

        // Screen probes (0x2d40) match inside [probe, probe + 0x2d40).
        assert_eq!(classify_resolve(all, Some(LIGHTING_PHASE), probe + 0x20, probe, alpha, opaque), Some(Kind::ProbeResolves));
        assert_eq!(classify_resolve(all, Some(LIGHTING_PHASE), probe + rayless_refl::PROBES_BINS, probe, alpha, opaque), None);

        // Alpha GI (0x2d20) matches only Alpha GI's learned base, never Primary Cache's 0x2d20 table.
        assert_eq!(classify_resolve(all, Some(LIGHTING_PHASE), alpha + 0x40, probe, alpha, opaque), Some(Kind::AlphaResolves));
        assert_eq!(classify_resolve(all, Some(LIGHTING_PHASE), primary + 0x40, probe, alpha, opaque), None);

        // Opaque reflections (0x2d60) match BOTH u1.4 and u1.6 in phase lighting (1), NEVER in phase scene, water (11).
        assert_eq!(classify_resolve(all, Some(LIGHTING_PHASE), opaque[0] + 0x20, probe, alpha, opaque), Some(Kind::OpaqueResolves));
        assert_eq!(classify_resolve(all, Some(LIGHTING_PHASE), opaque[1] + 0x20, probe, alpha, opaque), Some(Kind::OpaqueResolves));
        assert_eq!(classify_resolve(all, Some(11), opaque[0] + 0x20, probe, alpha, opaque), None);
        assert_eq!(classify_resolve(all, Some(11), opaque[1] + 0x20, probe, alpha, opaque), None);
        assert_eq!(classify_resolve(all, None, opaque[0] + 0x20, probe, alpha, opaque), None);

        // Zero bases or non-resting flags never match.
        assert_eq!(classify_resolve(State::NONE, Some(LIGHTING_PHASE), probe + 0x20, probe, alpha, opaque), None);
        assert_eq!(classify_resolve(all, Some(LIGHTING_PHASE), probe + 0x20, 0, 0, [0, 0]), None);
    }

    #[test]
    fn list_state_tracks_pending_alpha_base_only_across_clear_counts() {
        let mut list = ListState::default();
        list.pending_alpha_base = 0x16fec_2d40;
        // CS_ClearShaderBinCoordCounts preserves pending_alpha_base.
        assert_eq!(early_skip(&mut list, 0, Some(LIGHTING_PHASE), rayless_refl::BIN_EMPTIES, None), None);
        assert_eq!(list.pending_alpha_base, 0x16fec_2d40);
        // Any unrelated dispatch clears pending_alpha_base so Primary/Irradiance caches never alias Alpha GI.
        assert_eq!(early_skip(&mut list, 0, Some(LIGHTING_PHASE), "CS_Primary_GenerateShaderBins", None), None);
        assert_eq!(list.pending_alpha_base, 0);
    }

    #[test]
    fn non_alpha_chain_reusing_old_alpha_base_clears_stale_alpha_base() {
        let slot = AtomicU64::new(0x16fec_2d40);
        // An unrelated Primary/Irradiance base leaves `slot` intact.
        clear_stale_alpha_base(0x16fea_0000, &slot);
        assert_eq!(slot.load(Acquire), 0x16fec_2d40);
        // If reallocation hands Alpha GI's old address to Primary/Irradiance Cache, `slot` clears to 0.
        clear_stale_alpha_base(0x16fec_2d40, &slot);
        assert_eq!(slot.load(Acquire), 0);
        // Zero pending is a no-op.
        slot.store(0x17000_1000, Release);
        clear_stale_alpha_base(0, &slot);
        assert_eq!(slot.load(Acquire), 0x17000_1000);
    }

    #[test]
    fn log_line_appears_only_when_dispatches_were_left_out() {
        assert_eq!(said([0, 0, 0, 0, 0, 0]), None);
        let text = said([9, 315, 12, 213, 6, 420]).unwrap();
        assert!(text.contains("975 dispatches left out (315 probe resolves, 9 probe bins, 213 alpha resolves, 12 alpha bins, 420 opaque resolves, 6 opaque bins"), "{text}");
        assert!(text.contains("XIAOHU_NATIVE_PC_RESTED_HIT_BINS=0: not"), "{text}");
    }
}
