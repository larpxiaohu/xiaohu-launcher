//! Shared per-frame view guards for `lamps_hidden`, `water_hidden`, `water_calm`, and `water_rest` (`water_far`).
//!
//! All three parts must hold off when the camera is in a cutscene (`script_watch::cutscene_plays` or
//! `[0x9251CD0] >= 2`), when a planar or car mirror portal is drawn in this frame, or (for CPU Hi-Z
//! culling) when the camera cut on this frame (`[0x84A1025] != 0`).
//!
//! **What `0x5070890` really answers.** Not a setting and not merely "a mirror exists somewhere":
//! `0xE43B60` clears `[0x68B91B0] = 0` whenever no visible mirror portal was selected this frame and
//! sets it to non-zero (with `[slot + 0x58] != -1` and `[slot + 0xF0]` = portal visibility) only when
//! a mirror portal is active and drawn. `0x5070890` reads the double-buffered active slot for the
//! calling thread (`0x50708C0`: update slot `0x76583A0`, render slot `0x76584A0`) and returns
//! `[slot + 0xF0]`. Following the title's own callers (`0x15184D9..0x15184EA`, `0x3280B3F..0x3280B50`,
//! `0xB6AE65..0xB6AE82`), [`mirror_drawn`] checks `0x5070890() != 0 && !0xB6AEC0().is_null()`.
//!
//! **Why `0x849C034 / 0x849C035` are not checked here.** `[0x849C034]` is set to `1` once at startup
//! (`0x327BF80`) and never cleared; `[0x849C035]` is set to `1` on every frame of ordinary play in
//! `0x3280AC0` whenever the local player ped exists (reserving a shadow slot for player lights, not
//! marking a staged cutscene). Checking them disabled occlusion in 100% of ordinary gameplay frames.
use super::probe_rest::leads;

/// Functions of the title's called read-only: planar/car mirror portal drawn this frame (`0x5070890`),
/// and active mirror viewport (`0xB6AEC0`; null on update threads when no mirror viewport is set).
const MIRROR_ACTIVE: usize = 0x507_0890;
const MIRROR_VIEW: usize = 0xB6_AEC0;
/// Camera cut / first-frame flag (`0x84A1025`, set in `0x3280C70` on >0.7 m² jump, >8° snap, or camera change).
const CUT_FLAG: usize = 0x84A_1025;
/// Play/cutscene mode (`u32`, `>= 2` during cutscenes).
const MODE: usize = 0x925_1CD0;

/// Code checked before any caller relies on [`hold`].
const CODE: [(usize, &[u8]); 6] = [
    // call 0x5070890 (`MIRROR_ACTIVE`) inside `0x1518430`.
    (0x151_84D9, &[0xE8, 0xB2, 0x83, 0xB5, 0x03]),
    // call 0xB6AEC0 (`MIRROR_VIEW`) inside `0x1518430`.
    (0x151_84E2, &[0xE8, 0xD9, 0x29, 0x65, 0xFF]),
    // mov dil, byte ptr [0x84A1025] (`CUT_FLAG`) inside `0x1518430`.
    (0x151_8950, &[0x40, 0x8A, 0x3D, 0xCE, 0x86, 0xF8, 0x06]),
    // mov edx, dword ptr [0x9251CD0] (`MODE`).
    (0x2BC_2DC5, &[0x8B, 0x15, 0x05, 0xEF, 0x68, 0x06]),
    // `MIRROR_ACTIVE` prologue.
    (MIRROR_ACTIVE, &[0x48, 0x83, 0xEC, 0x28, 0x83, 0x3D, 0x15, 0x89, 0x84, 0x01, 0x00, 0x74, 0x0C, 0xE8, 0x1E, 0x00]),
    // `MIRROR_VIEW` prologue.
    (MIRROR_VIEW, &[0x56, 0x48, 0x83, 0xEC, 0x20, 0x8B, 0x05, 0x61, 0xDC, 0x29, 0x06, 0x65]),
];

/// RIP-relative targets checked by [`verify`]: `(target, disp_at, trailing_bytes)`.
const NAMED_AT: [(usize, usize, usize); 4] = [
    (MIRROR_ACTIVE, 0x151_84DA, 0),
    (MIRROR_VIEW, 0x151_84E3, 0),
    (CUT_FLAG, 0x151_8953, 0),
    (MODE, 0x2BC_2DC7, 0),
];

/// Why a view-dependent occlusion or far-water skip must hold off on this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Hold {
    Cutscene,
    Mode,
    Mirror,
    Cut,
}

/// Pure decision rule for [`hold`], keeping priority order (`Cutscene > Mode > Mirror > Cut`) testable without the game.
fn hold_of(cutscene: bool, mode_cutscene: bool, mirror: bool, cut: bool, check_cut: bool) -> Option<Hold> {
    if cutscene {
        Some(Hold::Cutscene)
    } else if mode_cutscene {
        Some(Hold::Mode)
    } else if mirror {
        Some(Hold::Mirror)
    } else if check_cut && cut {
        Some(Hold::Cut)
    } else {
        None
    }
}

/// Verifies the title's code and RIP-relative targets used by [`hold`].
///
/// # Safety
/// The title's program of this build is mapped at `base`.
pub(super) unsafe fn verify(base: usize) -> Result<(), String> {
    // SAFETY: code of the program mapped at `base`, by contract.
    let code = |rva: usize, len: usize| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) };
    if let Some((rva, _)) = CODE.iter().find(|(rva, bytes)| code(*rva, bytes.len()) != *bytes) {
        return Err(format!("+{rva:#x} is not the code expected"));
    }
    if let Some((place, at, after)) = NAMED_AT.iter().find(|&&(place, at, after)| leads(at, code(at, 4).try_into().unwrap_or_default(), after) != place) {
        return Err(format!("the code at +{at:#x} does not name +{place:#x}"));
    }
    Ok(())
}

/// Whether a planar or car mirror portal is active and drawn in this frame.
///
/// # Safety
/// `base` is the mapped title image verified by [`verify`].
unsafe fn mirror_drawn(base: usize) -> bool {
    type MirrorActiveFn = unsafe extern "system" fn() -> u8;
    type MirrorViewFn = unsafe extern "system" fn() -> *const u8;
    // SAFETY: verified by `verify`; both are read-only double-buffered queries of the title.
    unsafe {
        std::mem::transmute::<usize, MirrorActiveFn>(base + MIRROR_ACTIVE)() != 0
            && !std::mem::transmute::<usize, MirrorViewFn>(base + MIRROR_VIEW)().is_null()
    }
}

/// Shared guard check for `lamps_hidden`, `water_hidden`, and `water_rest` (`water_far`).
/// Returns `Some(Hold)` naming the first active reason to hold off on this frame, or `None` in ordinary play.
/// Pass `check_cut = true` for CPU Hi-Z culling (`lamps_hidden`, `water_hidden`), and `false` for `water_far`.
///
/// # Safety
/// `base` is the mapped title image verified by [`verify`].
pub(super) unsafe fn hold(base: usize, check_cut: bool) -> Option<Hold> {
    if crate::script_watch::cutscene_plays() {
        return Some(Hold::Cutscene);
    }
    // SAFETY: verified by `verify`; read-only title state.
    let (mode_cutscene, mirror, cut) = unsafe {
        let mode_cutscene = ((base + MODE) as *const u32).read_volatile() >= 2;
        let mirror = if mode_cutscene { false } else { mirror_drawn(base) };
        let cut = if mode_cutscene || mirror || !check_cut {
            false
        } else {
            ((base + CUT_FLAG) as *const u8).read_volatile() != 0
        };
        (mode_cutscene, mirror, cut)
    };
    hold_of(false, mode_cutscene, mirror, cut, check_cut)
}

/// Same as [`hold`], without the planar/car mirror guard: for `water_calm`, where nothing is left out
/// of the picture (`IN_PICTURE` and all water draws stay vanilla) and phase 17 keeps running at 30 Hz,
/// so waves seen in a mirror keep stepping at console rate instead of disappearing or freezing.
///
/// # Safety
/// `base` is the mapped title image verified by [`verify`].
pub(super) unsafe fn hold_without_mirror(base: usize, check_cut: bool) -> Option<Hold> {
    if crate::script_watch::cutscene_plays() {
        return Some(Hold::Cutscene);
    }
    // SAFETY: verified by `verify`; read-only title state.
    let (mode_cutscene, cut) = unsafe {
        let mode_cutscene = ((base + MODE) as *const u32).read_volatile() >= 2;
        let cut = if mode_cutscene || !check_cut {
            false
        } else {
            ((base + CUT_FLAG) as *const u8).read_volatile() != 0
        };
        (mode_cutscene, cut)
    };
    hold_of(false, mode_cutscene, false, cut, check_cut)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hold_priority_and_cut_flag_behavior() {
        assert_eq!(hold_of(false, false, false, false, true), None);
        assert_eq!(hold_of(false, false, false, true, false), None);
        assert_eq!(hold_of(false, false, false, true, true), Some(Hold::Cut));
        assert_eq!(hold_of(false, false, true, true, true), Some(Hold::Mirror));
        assert_eq!(hold_of(false, true, true, true, true), Some(Hold::Mode));
        assert_eq!(hold_of(true, true, true, true, true), Some(Hold::Cutscene));
        assert_eq!(hold_of(false, true, false, false, false), Some(Hold::Mode));
        assert_eq!(hold_of(false, false, true, false, false), Some(Hold::Mirror));
    }

    #[test]
    fn anchors_lead_to_expected_targets() {
        assert_eq!(leads(CODE[0].0 + 1, CODE[0].1[1..5].try_into().unwrap(), 0), MIRROR_ACTIVE);
        assert_eq!(leads(CODE[1].0 + 1, CODE[1].1[1..5].try_into().unwrap(), 0), MIRROR_VIEW);
        assert_eq!(leads(CODE[2].0 + 3, CODE[2].1[3..7].try_into().unwrap(), 0), CUT_FLAG);
        assert_eq!(leads(CODE[3].0 + 2, CODE[3].1[2..6].try_into().unwrap(), 0), MODE);
    }
}
