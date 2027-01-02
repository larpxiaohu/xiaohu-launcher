//! Without ray tracing, our own estimate overwrites the diffuse light that `CS_ScreenProbes_TemporalResolve` (`34fb51b8a0312e82`) writes on every
//! non-sky pixel (`render/estimate.rs`, `Role::Resolves`), whenever neither `SKY_LIGHT` nor `REFLECT_SKY` keeps the title's sky light.
//!
//! With `XIAOHU_NATIVE_PC_PROBES_SHINE=1` (off by itself; the part `probes_shine`), `34fb51b8a0312e82` runs shine-only stand-ins
//! (`34fb51b8a0312e82.active.shine.compute.hlsl` on active frames and `34fb51b8a0312e82.rested.shine.compute.hlsl` on frames at rest) that drop the
//! unread diffuse loads, diffuse history gathers, `light_nearby`/`light_round` fallbacks, and non-sky `lightOut` UAV stores while keeping specular,
//! clearcoat/translucent, half-res probe distance (`u1.26`), sky/hole clears (`lightOut = 0` for `ESTIMATE_RAISE_FAST`), and temporal history metadata
//! intact.
//!
//! On frames at rest without ray tracing, it also leaves out two passes in `gi/probes` whose outputs only `gather_rest::LEFT_OUT` reads across all
//! audited rayless scenes: `CS_ScreenProbes_PrefilterRadianceMips` (`17e736204a05a105`) and `CS_ScreenProbes_DownsampleDepthCoordMinMaxBuffer`
//! (`af702fa3ced4e6be`).
//!
//! Both `.dxil` files beside the sources are empty until compiled with `dxc`; while empty, the part refuses cleanly and nothing stands in.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

use super::gather_rest;
use super::pipelines::Made;
use super::plan::{Plan, Source, Words};
use super::recorder::Recorder;
use super::stand_in::StandIn;
use crate::engine::parts::PROBES_SHINE;

/// Passes in `gi/probes` whose outputs only `gather_rest::LEFT_OUT` reads when ray tracing is off:
/// `CS_ScreenProbes_PrefilterRadianceMips` (read only by `CS_FinalGather_0/1`) and
/// `CS_ScreenProbes_DownsampleDepthCoordMinMaxBuffer` (read only by `CS_ScreenProbes_ActivateProbes/ActivateRays`).
/// (Not left out, though no reader was found in seven scenes: water or smoke would go by an old one, `render/gather_rest.rs`; it costs 0.009 ms.)
pub(super) const DEAD_AT_REST: [u64; 1] = [0x17e7_3620_4a05_a105];

const ACTIVE_CODE: &[u8] = include_bytes!("../../shaders/programs/34fb51b8a0312e82.active.shine.dxil");
const RESTED_CODE: &[u8] = include_bytes!("../../shaders/programs/34fb51b8a0312e82.rested.shine.dxil");

static ACTIVE: StandIn = StandIn::new("the shine the probes gather without rays", ACTIVE_CODE, gather_rest::MIXING_WANTS);
static RESTED: StandIn = StandIn::new("the shine the probes gather at rest without rays", RESTED_CODE, gather_rest::MIXING_WANTS);

/// The word that says whether every other point has no light of this frame ([`super::half_gather`]).
const HALVES_AT: u32 = 7;

static ACTIVE_COUNT: AtomicU64 = AtomicU64::new(0);
static RESTED_COUNT: AtomicU64 = AtomicU64::new(0);
static SKIPPED_AT_REST: AtomicU64 = AtomicU64::new(0);
static FELL_BACK: AtomicU64 = AtomicU64::new(0);

/// Why the part is left out in this run, if so.
fn refuses(active: &[u8], rested: &[u8], rays: bool) -> Option<&'static str> {
    if rays {
        Some("ray tracing is on, where the title's own diffuse light is kept")
    } else if active.is_empty() || rested.is_empty() {
        Some("shaders/programs/34fb51b8a0312e82.{active,rested}.shine.dxil were never compiled")
    } else {
        None
    }
}

fn is_there() -> bool {
    static THERE: OnceLock<bool> = OnceLock::new();
    *THERE.get_or_init(|| {
        if !PROBES_SHINE.wanted() {
            return false;
        }
        let why = refuses(ACTIVE_CODE, RESTED_CODE, super::light::rays());
        match why {
            Some(why) => PROBES_SHINE.is_not(why),
            None => PROBES_SHINE.is_there("without rays, 34fb51b8 keeps shine alone and leaves unread rested probe passes out"),
        }
        why.is_none()
    })
}

/// Whether the program of this sum is `34fb51b8` and our shine-only stand-in is on just now.
pub(super) fn of(hash: u64) -> bool {
    hash == gather_rest::MIXES && is_there() && PROBES_SHINE.works()
}

/// Whether `hash` is one of the passes in `gi/probes` whose outputs nobody reads in a frame at rest without rays.
pub(super) fn dead_at_rest(hash: u64) -> bool {
    DEAD_AT_REST.contains(&hash) && is_there() && PROBES_SHINE.works()
}

/// Notes one rested pass left out by [`dead_at_rest`].
pub(super) fn counted_rest_skip() {
    SKIPPED_AT_REST.fetch_add(1, Relaxed);
}

fn has_halves(words: Option<&Words>) -> bool {
    words.is_some_and(|words| words.from.contains(&(HALVES_AT, Source::Halves)))
}

/// Whether the pack tells `34fb51b8` which points were left out by half-gather (`ud[1].w`).
fn is_told(plan: &Plan) -> bool {
    has_halves(plan.stages.first().and_then(|stage| stage.words.as_ref()))
}

fn format_line(active: u64, rested: u64, skipped: u64, fell_back: u64) -> Option<String> {
    if active == 0 && rested == 0 && skipped == 0 && fell_back == 0 {
        return None;
    }
    Some(format!(
        "the probes' shine without rays: {active} active, {rested} at rest, {skipped} rested passes left out, {fell_back} fell back"
    ))
}

/// Summary line for the regular report (`render/hooks.rs`).
pub(super) fn line() -> Option<String> {
    format_line(
        ACTIVE_COUNT.swap(0, Relaxed),
        RESTED_COUNT.swap(0, Relaxed),
        SKIPPED_AT_REST.swap(0, Relaxed),
        FELL_BACK.swap(0, Relaxed),
    )
}

impl Recorder {
    /// Replaces `34fb51b8` (active or at rest) with the matching shine-only stand-in while our own estimate overwrites its diffuse output unread.
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], behind [`Recorder::arguments`] (and behind [`Recorder::lights_again`] on frames at rest) right before the dispatch.
    pub(super) unsafe fn shines_probes_alone(&mut self, list: &ID3D12GraphicsCommandList7, made: &Made, rests: bool) {
        if !self.estimate_overwrites_diffuse() || (!rests && !is_told(&made.plan)) {
            FELL_BACK.fetch_add(1, Relaxed);
            return;
        }
        let stand_in = if rests { &RESTED } else { &ACTIVE };
        match stand_in.of(&self.shared().device, made) {
            Some(state) => {
                // SAFETY: a list of ours with this signature set; `ACTIVE` / `RESTED` holds the pipeline state for the renderer's lifetime.
                unsafe { list.SetPipelineState(&state) };
                self.forget_pipeline();
                if rests {
                    RESTED_COUNT.fetch_add(1, Relaxed);
                } else {
                    ACTIVE_COUNT.fetch_add(1, Relaxed);
                }
            }
            None => {
                FELL_BACK.fetch_add(1, Relaxed);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::plan::WordsAt;
    use super::super::recorder::estimate::estimate_overwrites;
    use super::*;

    #[test]
    fn refuses_when_rays_on_or_uncompiled() {
        assert_eq!(refuses(b"DXBC", b"DXBC", false), None);
        for (active, rested, rays) in [
            (&b""[..], &b"DXBC"[..], false),
            (&b"DXBC"[..], &b""[..], false),
            (&b""[..], &b""[..], false),
            (&b"DXBC"[..], &b"DXBC"[..], true),
        ] {
            assert!(refuses(active, rested, rays).is_some());
        }
    }

    #[test]
    fn estimate_overwrite_guards_every_condition() {
        assert!(estimate_overwrites(true, 0.8, 0.0, false, true, true));
        // Any single guard failing forces fallback to the full shader.
        assert!(!estimate_overwrites(false, 0.8, 0.0, false, true, true), "rays on");
        assert!(!estimate_overwrites(true, 0.0, 0.0, false, true, true), "share zero");
        assert!(!estimate_overwrites(true, 0.8, 0.5, false, true, true), "neutral mode");
        assert!(!estimate_overwrites(true, 0.8, 0.0, true, true, true), "keeps sky");
        assert!(!estimate_overwrites(true, 0.8, 0.0, false, false, true), "cells/points not ready");
        assert!(!estimate_overwrites(true, 0.8, 0.0, false, true, false), "estimate passes missing");
    }

    #[test]
    fn dead_at_rest_lists_only_the_unread_pass() {
        assert_eq!(DEAD_AT_REST, [0x17e7_3620_4a05_a105]);
        assert!(!DEAD_AT_REST.contains(&0xaf70_2fa3_ced4_e6be), "water and smoke read it");
        assert!(!DEAD_AT_REST.contains(&gather_rest::MIXES));
        if std::env::var_os("XIAOHU_NATIVE_PC_PROBES_SHINE").is_none() && std::env::var_os("XIAOHU_NATIVE_PC_PARTS").is_none() {
            assert!(!dead_at_rest(DEAD_AT_REST[0]));
        }
    }

    #[test]
    fn nothing_stands_in_where_nobody_asked() {
        if std::env::var_os("XIAOHU_NATIVE_PC_PROBES_SHINE").is_none() && std::env::var_os("XIAOHU_NATIVE_PC_PARTS").is_none() {
            assert!(!of(gather_rest::MIXES));
        }
        assert!(!of(0x2dc3_64df_5d32_78b8), "another program");
    }

    #[test]
    fn halves_word_check_matches_plan() {
        let with = Words { at: WordsAt::Constants { param: 0 }, count: 8, from: vec![(HALVES_AT, Source::Halves)] };
        let without = Words { at: WordsAt::Constants { param: 0 }, count: 8, from: vec![(6, Source::RawShifts)] };
        assert!(has_halves(Some(&with)));
        assert!(!has_halves(Some(&without)));
        assert!(!has_halves(None));
    }

    #[test]
    fn format_line_reports_counts_and_omits_zero() {
        assert_eq!(format_line(0, 0, 0, 0), None);
        assert_eq!(
            format_line(12, 18, 36, 1).as_deref(),
            Some("the probes' shine without rays: 12 active, 18 at rest, 36 rested passes left out, 1 fell back")
        );
    }

    /// (Empty until compiled with `dxc`.)
    #[test]
    fn our_programs_are_dxbc_or_empty() {
        for code in [ACTIVE_CODE, RESTED_CODE] {
            assert!(
                code.is_empty()
                    || (code.len() >= 28
                        && code.starts_with(b"DXBC")
                        && u32::from_le_bytes(code[24..28].try_into().unwrap()) as usize == code.len())
            );
        }
    }
}
