//! Bit-exact fast form of `CS_ProjDecalClassify` (`0e90505eff274aa4`, `XIAOHU_NATIVE_PC_PROJ_DECAL_FAST=1`,
//! `proj_decal_fast` among the parts that take turns; off by itself until measured).
//!
//! Uses [`super::stand_in::StandIn`] against the pack's `0e90505eff274aa4` binding layout (identical on
//! NVIDIA, AMD, and Intel packs), so it toggles live per turn without rebuilding `render.pack` and falls
//! back cleanly to the pack's program if the `.dxil` placeholder has not been compiled yet
//! (`native/tools/proj-decal-fast.ps1`).
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

use super::pipelines::Made;
use super::recorder::Recorder;
use super::stand_in::{Place, StandIn, Wants};
use crate::engine::parts::PROJ_DECAL_FAST;

/// `CS_ProjDecalClassify`.
pub(super) const HASH: u64 = 0x0e90_505e_ff27_4aa4;

pub(super) const FAST_PROGRAM: &[u8] = include_bytes!("../../shaders/programs/0e90505eff274aa4.fast.dxil");

const CONSTANTS: &[Place] = &[(1, 5)];
const RAW: &[Place] = &[];
const READ: &[Place] = &[(0, 30), (0, 43), (1, 1)];
const WRITTEN: &[Place] = &[(0, 108), (1, 2), (1, 3), (1, 4)];

/// Matches `0e90505eff274aa4.compute.hlsl` and `render.pack` (`b128=(1,5)`, `t0..t2=(0,30),(0,43),(1,1)`,
/// `u0..u3=(0,108),(1,2),(1,3),(1,4)`, `table_1=5`, `shifts=6`).
static FAST_BY_HAND: StandIn = StandIn::new(
    "the projected decals' classifier (fast)",
    FAST_PROGRAM,
    Wants { constants: CONSTANTS, raw: RAW, read: READ, written: WRITTEN, shifts: 6, table_1: Some(5) },
);

/// Passes that ran with our fast program since the last line, and with the pack's while this part was asked for.
static OURS: AtomicU64 = AtomicU64::new(0);
static THEIRS: AtomicU64 = AtomicU64::new(0);

fn known(hash: u64) -> Option<&'static StandIn> {
    (hash == HASH).then_some(&FAST_BY_HAND)
}

/// Our fast stand-in for `CS_ProjDecalClassify`, if enabled and compiled.
#[inline]
pub(super) fn of(hash: u64) -> Option<&'static StandIn> {
    let ours = known(hash)?;
    if !PROJ_DECAL_FAST.is_asked_for() {
        return None;
    }
    let on = PROJ_DECAL_FAST.on() && ours.has_program();
    if !on {
        THEIRS.fetch_add(1, Relaxed);
    }
    on.then_some(ours)
}

/// For the log: since the last time.
pub(super) fn line() -> Option<String> {
    said(OURS.swap(0, Relaxed), THEIRS.swap(0, Relaxed))
}

fn said(ours: u64, theirs: u64) -> Option<String> {
    (ours + theirs > 0).then(|| {
        format!(
            "projected decals' classifier: {ours} passes with our fast program, {theirs} with the pack's (XIAOHU_NATIVE_PC_PROJ_DECAL_FAST=0: always)"
        )
    })
}

impl Recorder {
    /// Right before the dispatch: our fast `CS_ProjDecalClassify` in place of the pack's.
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], behind [`Recorder::arguments`] for the pipeline `made`.
    pub(super) unsafe fn proj_decal_by_hand(&mut self, list: &ID3D12GraphicsCommandList7, made: &Made, ours: &'static StandIn) {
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
    fn only_proj_decal_classify_is_meant() {
        assert!(known(HASH).is_some_and(|ours| std::ptr::eq(ours, &FAST_BY_HAND)));
        for other in [0xf0c9_1b4d_2578_f5bf, 0x565c_c0b3_8920_b229, 0] {
            assert!(known(other).is_none(), "{other:016x}");
        }
        if std::env::var_os("XIAOHU_NATIVE_PC_PROJ_DECAL_FAST").is_none()
            && std::env::var_os("XIAOHU_NATIVE_PC_PARTS").is_none()
        {
            assert!(of(HASH).is_none());
        }
    }

    #[test]
    fn fast_program_is_empty_placeholder_or_valid_dxbc() {
        let ok = FAST_PROGRAM.is_empty()
            || (FAST_PROGRAM.starts_with(b"DXBC")
                && u32::from_le_bytes(FAST_PROGRAM[24..28].try_into().unwrap()) as usize == FAST_PROGRAM.len());
        assert!(ok, "0e90505eff274aa4.fast.dxil has to be empty or made from its source (`native/tools/proj-decal-fast.ps1`)");
    }

    #[test]
    fn wants_match_fast_shader_registers() {
        const SRC: &str = include_str!("../../shaders/programs/0e90505eff274aa4.fast.compute.hlsl");
        assert!(SRC.contains("register(b0, space0)"));
        assert!(SRC.contains("register(b128, space1)"));
        for reg in 0..READ.len() {
            assert!(SRC.contains(&format!("register(t{reg}, space2)")), "missing t{reg}");
        }
        for reg in 0..WRITTEN.len() {
            assert!(SRC.contains(&format!("register(u{reg}, space2)")), "missing u{reg}");
        }
        assert_eq!(CONSTANTS, &[(1, 5)]);
        assert!(RAW.is_empty());
        assert_eq!(READ, &[(0, 30), (0, 43), (1, 1)]);
        assert_eq!(WRITTEN, &[(0, 108), (1, 2), (1, 3), (1, 4)]);
    }

    #[test]
    fn the_log_says_nothing_when_unused() {
        assert_eq!(said(0, 0), None);
        let line = said(240, 8).unwrap();
        assert!(line.contains("240 passes with our fast program, 8 with the pack's"), "{line}");
    }
}
