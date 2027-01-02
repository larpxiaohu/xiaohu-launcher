//! The sun's shadow in tiles, where the title works it out for every other pixel: programs by hand in the place of the translations
//! (`XIAOHU_NATIVE_FAST_SUN_CHEQUERED=1`, `sun_chequered` among the parts that take turns; off until it is measured).
//!
//! The title has two forms of these passes. For every pixel there are programs by hand ([`super::renewed`], `shaders/replace`). In the evening, in busy places
//! and in the rain it takes every other pixel, and there the translations run: 344 and 409 KB, two lanes of the console's in one of the card's threads, so many
//! registers that 6 or 7 threads of 48 find room (a trace of 1 Jan 2027, `PM-TRACE2.md`).
//!
//! What ours do is in the head of `shaders/programs/sun_chequered.hlsli`. They bind what the pack's own bind, so they run with every pack for an NVIDIA card there is
//! ([`super::stand_in`]): nobody's pack is made anew, and the two are compiled beside the game when the first list asks. Until then, and with any pack that binds
//! something else, the pack's run.
//!
//! On NVIDIA's cards on Windows alone, and not where the driver is said to make the full form's program wrong ([`super::renewed`], `sun_holds`).
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

use super::pipelines::Made;
use super::recorder::Recorder;
use super::stand_in::{Place, StandIn, Wants};
use crate::engine::parts::{SUN_CHEQUERED, SUN_CHEQUERED_LEAN, SUN_EVERY_OTHER};

/// CS_ShadowRenderTiledCascadesCB.
pub(super) const PLAIN: u64 = 0xbe6c_e5d8_49d5_1127;
/// CS_ShadowRenderTiledCascadesAlphaCB: tiles with casters that let light through in a colour.
pub(super) const TINTED: u64 = 0x922e_1d0e_e1e1_9a85;

pub(super) const PLAIN_PROGRAM: &[u8] = include_bytes!("../../shaders/programs/be6ce5d849d51127.dxil");
pub(super) const TINTED_PROGRAM: &[u8] = include_bytes!("../../shaders/programs/922e1d0ee1e19a85.dxil");
pub(super) const PLAIN_LEAN_PROGRAM: &[u8] = include_bytes!("../../shaders/programs/be6ce5d849d51127.lean.dxil");
pub(super) const TINTED_LEAN_PROGRAM: &[u8] = include_bytes!("../../shaders/programs/922e1d0ee1e19a85.lean.dxil");

const CONSTANTS: &[Place] = &[(1, 9), (1, 7), (1, 8), (0, 67), (0, 66), (0, 68), (0, 69), (1, 6)];
const RAW: &[Place] = &[(1, 0), (1, 4), (0, 10), (0, 9)];
const WRITTEN: &[Place] = &[(0, 60), (0, 62), (0, 63)];
const PLAIN_READ: &[Place] = &[
    (0, 3), (0, 15), (0, 17), (0, 19), (1, 1), (0, 27), (0, 55), (0, 53), (0, 42), (0, 41), (0, 47), (0, 37), (0, 26), (0, 28), (0, 38), (0, 39), (0, 57), (0, 59),
    (0, 5), (0, 22), (0, 25), (0, 30), (0, 31), (0, 33), (0, 34), (0, 36), (0, 43), (0, 52), (0, 58), (1, 5),
];
const TINTED_READ: &[Place] = &[
    (0, 3), (0, 15), (0, 17), (0, 19), (1, 1), (0, 27), (0, 33), (0, 55), (0, 31), (0, 53), (0, 42), (0, 41), (0, 47), (0, 37), (0, 26), (0, 28), (0, 38), (0, 39),
    (0, 57), (0, 59), (0, 5), (0, 22), (0, 25), (0, 30), (0, 34), (0, 36), (0, 43), (0, 52), (0, 58), (1, 5),
];

/// The registers as the packs of 28 December 2026 and later have them (`render.pack`, NVIDIA's).
static PLAIN_BY_HAND: StandIn = StandIn::new(
    "the sun's shadow for every other pixel",
    PLAIN_PROGRAM,
    Wants { constants: CONSTANTS, raw: RAW, read: PLAIN_READ, written: WRITTEN, shifts: 8, table_1: Some(5) },
);
static TINTED_BY_HAND: StandIn = StandIn::new(
    "the sun's shadow through colours for every other pixel",
    TINTED_PROGRAM,
    Wants { constants: CONSTANTS, raw: RAW, read: TINTED_READ, written: WRITTEN, shifts: 8, table_1: Some(5) },
);
static PLAIN_LEAN_BY_HAND: StandIn = StandIn::new(
    "the sun's shadow for every other pixel (lean)",
    PLAIN_LEAN_PROGRAM,
    Wants { constants: CONSTANTS, raw: RAW, read: PLAIN_READ, written: WRITTEN, shifts: 8, table_1: Some(5) },
);
static TINTED_LEAN_BY_HAND: StandIn = StandIn::new(
    "the sun's shadow through colours for every other pixel (lean)",
    TINTED_LEAN_PROGRAM,
    Wants { constants: CONSTANTS, raw: RAW, read: TINTED_READ, written: WRITTEN, shifts: 8, table_1: Some(5) },
);

/// Passes that ran with ours since the last line, how many of those used the lean form, and passes with the pack's.
static OURS: AtomicU64 = AtomicU64::new(0);
static OURS_LEAN: AtomicU64 = AtomicU64::new(0);
static THEIRS: AtomicU64 = AtomicU64::new(0);

fn known(hash: u64) -> Option<&'static StandIn> {
    match hash {
        PLAIN => Some(&PLAIN_BY_HAND),
        TINTED => Some(&TINTED_BY_HAND),
        _ => None,
    }
}

fn known_lean(hash: u64) -> Option<&'static StandIn> {
    match hash {
        PLAIN => Some(&PLAIN_LEAN_BY_HAND),
        TINTED => Some(&TINTED_LEAN_BY_HAND),
        _ => None,
    }
}

fn is_lean(ours: &'static StandIn) -> bool {
    std::ptr::eq(ours, &PLAIN_LEAN_BY_HAND) || std::ptr::eq(ours, &TINTED_LEAN_BY_HAND)
}

/// Whether either hand-written checkerboard part wants startup pre-compilation on this card and driver.
pub(super) fn wants_warm() -> bool {
    super::renewed::sun_driver_is_right() && (SUN_CHEQUERED.wanted() || SUN_EVERY_OTHER.wanted())
}

/// Triggers background compilation of the hand-written checkerboard program for `hash` before the title
/// first dispatches it, so [`is_ready`] can become true by day without running a translated fallback frame.
pub(super) fn warm(device: &ID3D12Device, hash: u64, made: &Made) {
    if let Some(ours) = known(hash) {
        let _ = ours.of(device, made);
    }
    if SUN_CHEQUERED_LEAN.wanted()
        && let Some(lean) = known_lean(hash).filter(|lean| lean.has_program())
    {
        let _ = lean.of(device, made);
    }
}

/// Ours for the program of this sum, if it is one of the two and somebody wants it on this card.
#[inline]
pub(super) fn of(hash: u64) -> Option<&'static StandIn> {
    let ours = known(hash)?;
    let on = super::renewed::sun_driver_is_right() && (SUN_CHEQUERED.on() || SUN_EVERY_OTHER.on());
    if !on {
        THEIRS.fetch_add(1, Relaxed);
        return None;
    }
    if SUN_CHEQUERED_LEAN.on() {
        if let Some(lean) = known_lean(hash).filter(|lean| lean.has_program()) {
            return Some(lean);
        }
    }
    Some(ours)
}

/// Whether both hand-written checkerboard programs are compiled and enabled on this card and driver.
/// Checks `is_there()` first so early callers never initialize parts before card detection.
#[inline]
pub(crate) fn is_ready() -> bool {
    let plain = PLAIN_BY_HAND.is_there() || PLAIN_LEAN_BY_HAND.is_there();
    let tinted = TINTED_BY_HAND.is_there() || TINTED_LEAN_BY_HAND.is_there();
    plain && tinted && super::renewed::sun_driver_is_right() && (SUN_CHEQUERED.on() || SUN_EVERY_OTHER.on())
}

/// For the log: since the last time.
pub(super) fn line() -> Option<String> {
    said(OURS.swap(0, Relaxed), OURS_LEAN.swap(0, Relaxed), THEIRS.swap(0, Relaxed))
}

/// (Nothing while nobody asks for ours: how often the title takes this form is in the log of its programs.)
fn said(ours: u64, lean: u64, theirs: u64) -> Option<String> {
    (ours > 0).then(|| {
        if lean > 0 {
            format!(
                "the sun's shadow for every other pixel: {ours} passes with our programs ({lean} lean), {theirs} with the pack's \
                 (XIAOHU_NATIVE_FAST_SUN_CHEQUERED=0: always; XIAOHU_NATIVE_PC_SUN_CHEQUERED_LEAN=0: standard)"
            )
        } else {
            format!("the sun's shadow for every other pixel: {ours} passes with our programs, {theirs} with the pack's (XIAOHU_NATIVE_FAST_SUN_CHEQUERED=0: always)")
        }
    })
}

impl Recorder {
    /// Right before the dispatch: our program in the place of the title's, with everything that was put together for that.
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], behind [`Recorder::arguments`] for the pipeline `made`.
    pub(super) unsafe fn suns_tiles_by_hand(&mut self, list: &ID3D12GraphicsCommandList7, made: &Made, ours: &'static StandIn) {
        // SAFETY: `list` is open behind `Recorder::arguments` with `made`'s root signature set.
        if unsafe { ours.set(&self.shared().device, made, list) } {
            self.forget_pipeline();
            OURS.fetch_add(1, Relaxed);
            if is_lean(ours) {
                OURS_LEAN.fetch_add(1, Relaxed);
            }
        } else {
            THEIRS.fetch_add(1, Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_two_programs_are_meant() {
        assert!(known(PLAIN).is_some_and(|ours| std::ptr::eq(ours, &PLAIN_BY_HAND)) && known(TINTED).is_some_and(|ours| std::ptr::eq(ours, &TINTED_BY_HAND)));
        assert!(known_lean(PLAIN).is_some_and(is_lean) && known_lean(TINTED).is_some_and(is_lean));
        assert!(!is_lean(&PLAIN_BY_HAND) && !is_lean(&TINTED_BY_HAND));
        // The same for every pixel, which others have.
        for other in [0x191e_caed_66ee_a3b1, 0xab54_55fc_6abb_804f, 0] {
            assert!(known(other).is_none() && known_lean(other).is_none(), "{other:016x}");
        }
        // Nobody has said which card it is.
        assert!(of(PLAIN).is_none());
        assert!(!is_ready());
    }

    #[test]
    fn our_programs_are_two() {
        for (program, name) in [(PLAIN_PROGRAM, "be6ce5d849d51127"), (TINTED_PROGRAM, "922e1d0ee1e19a85")] {
            let is_one = program.starts_with(b"DXBC") && u32::from_le_bytes(program[24..28].try_into().unwrap()) as usize == program.len();
            assert!(is_one, "{name}.dxil has to be made from its source (`native/tools/sun-chequered.ps1`)");
        }
        for (program, name) in [(PLAIN_LEAN_PROGRAM, "be6ce5d849d51127.lean"), (TINTED_LEAN_PROGRAM, "922e1d0ee1e19a85.lean")] {
            let is_one = program.is_empty()
                || (program.starts_with(b"DXBC") && u32::from_le_bytes(program[24..28].try_into().unwrap()) as usize == program.len());
            assert!(is_one, "{name}.dxil has to be empty or made from its source (`native/tools/sun-chequered-lean.ps1`)");
        }
    }

    /// The source takes each view where the list here has it, by the name it has there: table and byte offset.
    #[test]
    fn the_source_takes_each_view_where_its_list_has_it() {
        const SOURCE: &str = include_str!("../../shaders/programs/sun_chequered.hlsli");
        let (common, rest) = SOURCE.split_once("#if SUN_TINTED\nTexture2D").expect("the registers of the two");
        let (tinted, rest) = rest.split_once("#else\n").unwrap();
        let (plain, behind) = rest.split_once("#endif\n").unwrap();
        let (tinted, behind) = (format!("Texture2D{tinted}"), behind.split_once("RWBuffer").unwrap().0);
        for (ours, own) in [(&PLAIN_BY_HAND, plain), (&TINTED_BY_HAND, &*tinted)] {
            let mut seen = 0;
            for line in common.lines().chain(own.lines()).chain(behind.lines()) {
                let Some((name, register)) = line.split_once(" : register(t").filter(|(_, rest)| rest.contains("space2")) else { continue };
                let register: usize = register.split(',').next().unwrap().parse().unwrap();
                let name = name.rsplit(' ').next().unwrap();
                let mut of = name.split('_').skip(1);
                let table: u8 = of.next().unwrap().parse().unwrap();
                let offset = u32::from_str_radix(of.next().unwrap(), 16).unwrap();
                assert_eq!(ours.reads(register), Some((table, offset / 32)), "{name} at t{register}");
                seen += 1;
            }
            assert_eq!(seen, 30);
            assert_eq!(ours.reads(30), None);
        }
    }

    #[test]
    fn the_log_says_nothing_where_ours_never_ran() {
        assert_eq!((said(0, 0, 0), said(0, 0, 9)), (None, None));
        assert!(said(7, 0, 2).unwrap().contains("7 passes with our programs, 2 with the pack's"));
        assert!(said(7, 5, 2).unwrap().contains("7 passes with our programs (5 lean), 2 with the pack's"));
    }
}
