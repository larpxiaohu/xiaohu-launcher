//! Bit-exact lean form of `CS_GenerateMaterialMasks` (`f0c91b4d2578f5bf`, `XIAOHU_NATIVE_PC_MATERIAL_MASKS_LEAN=1`, `material_masks_lean` among
//! the parts that take turns; off by itself until measured).
//!
//! Uses [`super::stand_in::StandIn`] against the NVIDIA tabled pack layout (`native/shaders/replace/f0c91b4d2578f5bf.compute.tabled`), so it
//! toggles live per turn without rebuilding `render.pack`, stays off on AMD (where `f0c91b4d` uses the translation, `render/renewed.rs`), and
//! falls back cleanly to the pack's program if the `.dxil` placeholder has not been compiled yet (`native/tools/material-masks-lean.ps1`).
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

use super::pipelines::Made;
use super::recorder::Recorder;
use super::stand_in::{Place, StandIn, Wants};
use crate::engine::parts::MATERIAL_MASKS_LEAN;

/// CS_GenerateMaterialMasks.
pub(super) const HASH: u64 = 0xf0c9_1b4d_2578_f5bf;

pub(super) const LEAN_PROGRAM: &[u8] = include_bytes!("../../shaders/programs/f0c91b4d2578f5bf.lean.tabled.dxil");

const CONSTANTS: &[Place] = &[(0, 172), (0, 174), (0, 177), (0, 178), (1, 8)];
const RAW: &[Place] = &[(0, 24), (1, 0), (0, 22)];
const READ: &[Place] = &[
    (0, 31), (0, 2), (0, 15), (0, 42), (0, 13), (0, 46), (0, 52), (0, 54), (0, 61), (0, 73),
    (0, 83), (0, 94), (0, 109), (0, 110), (0, 124), (0, 125), (0, 127), (0, 146), (0, 158), (0, 164),
];
const WRITTEN: &[Place] = &[(1, 2), (1, 6), (1, 1), (1, 3), (1, 4), (1, 5), (1, 7)];

/// Matches `native/shaders/replace/f0c91b4d2578f5bf.compute.tabled` (NVIDIA tabled pack).
static LEAN_BY_HAND: StandIn = StandIn::new(
    "the material masks (lean)",
    LEAN_PROGRAM,
    Wants { constants: CONSTANTS, raw: RAW, read: READ, written: WRITTEN, shifts: 10, table_1: None },
);

/// Passes that ran with our lean program since the last line, and with the pack's while this part was asked for.
static OURS: AtomicU64 = AtomicU64::new(0);
static THEIRS: AtomicU64 = AtomicU64::new(0);

fn known(hash: u64) -> Option<&'static StandIn> {
    (hash == HASH).then_some(&LEAN_BY_HAND)
}

/// Our lean stand-in for `CS_GenerateMaterialMasks`, if enabled on a supported card and compiled.
#[inline]
pub(super) fn of(hash: u64) -> Option<&'static StandIn> {
    let ours = known(hash)?;
    if !MATERIAL_MASKS_LEAN.is_asked_for() {
        return None;
    }
    let on = super::card::is_nvidias() && MATERIAL_MASKS_LEAN.on() && ours.has_program();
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
            "the material masks: {ours} passes with our lean program, {theirs} with the pack's \
             (XIAOHU_NATIVE_PC_MATERIAL_MASKS_LEAN=0: always)"
        )
    })
}

impl Recorder {
    /// Right before the dispatch: our lean `CS_GenerateMaterialMasks` in place of the pack's.
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], behind [`Recorder::arguments`] for the pipeline `made`.
    pub(super) unsafe fn material_masks_by_hand(&mut self, list: &ID3D12GraphicsCommandList7, made: &Made, ours: &'static StandIn) {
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
    fn only_material_masks_is_meant() {
        assert!(known(HASH).is_some_and(|ours| std::ptr::eq(ours, &LEAN_BY_HAND)));
        for other in [0xbad0_1f53_f532_48e5, 0x191e_caed_66ee_a3b1, 0] {
            assert!(known(other).is_none(), "{other:016x}");
        }
        assert!(of(HASH).is_none());
    }

    #[test]
    fn lean_program_is_empty_placeholder_or_valid_dxbc() {
        let ok = LEAN_PROGRAM.is_empty()
            || (LEAN_PROGRAM.starts_with(b"DXBC") && u32::from_le_bytes(LEAN_PROGRAM[24..28].try_into().unwrap()) as usize == LEAN_PROGRAM.len());
        assert!(ok, "f0c91b4d2578f5bf.lean.tabled.dxil has to be empty or made from its source (`native/tools/material-masks-lean.ps1`)");
    }

    /// Every binding in `Wants` matches `native/shaders/replace/f0c91b4d2578f5bf.compute.tabled` register for register.
    #[test]
    fn wants_matches_tabled_spec() {
        const SPEC: &str = include_str!("../../../../shaders/replace/f0c91b4d2578f5bf.compute.tabled");
        let (mut constants, mut raw, mut read, mut written) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut shifts = None;
        for line in SPEC.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
            let parts: Vec<&str> = line.split_whitespace().collect();
            match parts.as_slice() {
                ["user", idx, "shifts"] => shifts = Some(idx.parse::<u32>().unwrap()),
                ["constants", reg, slot, entry] => constants.push((reg.parse::<u32>().unwrap(), (slot.parse::<u8>().unwrap(), entry.parse::<u32>().unwrap()))),
                ["raw", reg, slot, entry, _] => raw.push((reg.parse::<u32>().unwrap(), (slot.parse::<u8>().unwrap(), entry.parse::<u32>().unwrap()))),
                ["view", reg, slot, entry, _] => read.push((reg.parse::<u32>().unwrap(), (slot.parse::<u8>().unwrap(), entry.parse::<u32>().unwrap()))),
                ["unordered", reg, slot, entry, _] => written.push((reg.parse::<u32>().unwrap(), (slot.parse::<u8>().unwrap(), entry.parse::<u32>().unwrap()))),
                _ => {}
            }
        }
        assert_eq!(shifts, Some(10));
        let strip = |mut v: Vec<(u32, Place)>, start: u32| -> Vec<Place> {
            v.sort_by_key(|(reg, _)| *reg);
            for (i, (reg, _)) in v.iter().enumerate() {
                assert_eq!(*reg, start + i as u32);
            }
            v.into_iter().map(|(_, place)| place).collect()
        };
        assert_eq!(strip(constants, 128), CONSTANTS);
        assert_eq!(strip(raw, 128), RAW);
        assert_eq!(strip(read, 0), READ);
        assert_eq!(strip(written, 0), WRITTEN);
    }

    #[test]
    fn the_log_says_nothing_when_unused() {
        assert_eq!(said(0, 0), None);
        let line = said(120, 4).unwrap();
        assert!(line.contains("120 passes with our lean program, 4 with the pack's"), "{line}");
    }
}
