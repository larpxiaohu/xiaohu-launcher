//! The sun's shadows near the eye have sharper edges (`XIAOHU_NATIVE_SHADOW_SHARPNESS=1`, or 5 to 50 for how much; turned on at 30 by Crisp shadows,
//! which is on by itself since 2 Jan 2027, and `=0` or an off word turns it off again; without either, not one byte of the title changes).
//!
//! How soft the edge of a shadow is goes by how wide the sun is in the sky, which the title has as half a degree ([`SUN`]) and multiplies by in two places
//! ([`AT`]). Over the finest of its shadow maps that makes a wide soft rim round people, cars and railings close by. Both places read a number of ours
//! instead, by `100^(n / 100)` smaller. The filter stays the title's, with as many samples as before, so it costs the card nothing.
//!
//! Above 50 the filter would be narrower than a point of the map: steps and crawling edges instead of a soft rim. So that is the most.
//!
//! The places are those of our own Classic (`apps/xiaohu/src/sunshadow.rs`, `crates/xiaohu-hle/src/sunreach.rs`, GPL-3.0-or-later).
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

use xiaohu_native_loader::{DetourError, near_data, patch};

use super::parts::SHADOW_SHARPNESS;

const SWITCH: &str = "XIAOHU_NATIVE_SHADOW_SHARPNESS";
/// With `=1`: `100^0.30`, about twice as narrow. And the least and the most a number can ask for (`50`: ten times as narrow).
const USUAL: f32 = 30.0;
const LEAST: f32 = 5.0;
const MOST: f32 = 50.0;

/// Half a degree, as the title has it (0.5 in radians), and where.
const SUN: u32 = 0x3c0e_fa35;
const SUN_AT: usize = 0x615_be20;
/// `vmulss xmm0, xmm0, [rip + the way to SUN_AT]`, both times.
const AT: [usize; 2] = [0x97_feb0, 0x97_eb10];
const MULTIPLIES: [u8; 4] = [0xc5, 0xfa, 0x59, 0x05];

/// Where our number is, and what it is while the part works.
static OURS: OnceLock<(usize, u32)> = OnceLock::new();

/// What a word of the switch asks for: nought is off. None: it is no number, so the switch's own words count.
fn asks(text: &str) -> Option<f32> {
    let n = text.trim().trim_end_matches('%').trim_end().parse::<f32>().ok().filter(|n| n.is_finite())?;
    Some(if n <= 0.0 { 0.0 } else if n == 1.0 { USUAL } else { n.clamp(LEAST, MOST) })
}

/// The sun's width with so much.
fn width(sharper: f32) -> f32 {
    f32::from_bits(SUN) / 100f32.powf(sharper / 100.0)
}

/// The instruction at `site` when its number is at `number`.
fn reads(site: usize, number: usize) -> Option<[u8; 8]> {
    let way = i32::try_from(number as i64 - (site + 8) as i64).ok()?;
    let mut code = [0; 8];
    code[..4].copy_from_slice(&MULTIPLIES);
    code[4..].copy_from_slice(&way.to_le_bytes());
    Some(code)
}

/// The number is ours while the part works, and the title's while a scene or the turns hold it off.
pub(super) fn follow() {
    let Some(&(number, ours)) = OURS.get() else { return };
    // SAFETY: four bytes of ours on their own size, which are never freed; the title only reads them.
    unsafe { &*(number as *const AtomicU32) }.store(if SHADOW_SHARPNESS.works() { ours } else { SUN }, Relaxed);
}

/// Has both places read a number of ours, which is the title's until [`follow`]: where it is.
///
/// # Safety
/// As [`install`].
unsafe fn place(base: usize) -> Result<usize, String> {
    let said = |e: DetourError| e.to_string();
    // SAFETY: inside the image, by contract.
    let is = |at: usize, code: &[u8]| unsafe { std::slice::from_raw_parts((base + at) as *const u8, code.len()) == code };
    let far = "their number is out of reach";
    let was = [reads(AT[0], SUN_AT).ok_or(far)?, reads(AT[1], SUN_AT).ok_or(far)?];
    if !is(SUN_AT, &SUN.to_le_bytes()) || !is(AT[0], &was[0]) || !is(AT[1], &was[1]) {
        return Err("the code is not what it should be".into());
    }
    let number = near_data(base + AT[0], 4).map_err(said)?;
    // SAFETY: four bytes of ours, which nobody else has yet.
    unsafe { (number as *mut u32).write(SUN) };
    let new = [reads(base + AT[0], number).ok_or(far)?, reads(base + AT[1], number).ok_or(far)?];
    // SAFETY: by contract; the bytes are compared, and each instruction reads four bytes as before. (Should the second fail, the first goes on with the
    // title's own number, which nobody changes then.)
    unsafe { patch(base + AT[0], &was[0], &new[0]).and_then(|()| patch(base + AT[1], &was[1], &new[1])) }.map_err(said)?;
    Ok(number)
}

/// Resolves the requested sharpness from an explicit env value, the part switch, or Crisp shadows.
/// An explicit env value (including `0` or `off`) always wins over Crisp shadows.
fn requested(env: Option<&str>, part_wanted: bool, crisp: bool) -> f32 {
    match env.map(str::trim).filter(|s| !s.is_empty()) {
        Some(text) => asks(text).unwrap_or(if part_wanted { USUAL } else { 0.0 }),
        None => if part_wanted || crisp { USUAL } else { 0.0 },
    }
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) {
    let sharper = requested(
        std::env::var(SWITCH).ok().as_deref(),
        SHADOW_SHARPNESS.wanted(),
        super::crisp_shadows::wants_shadow_sharpness(),
    );
    if sharper == 0.0 {
        return;
    }
    // SAFETY: by contract.
    match unsafe { place(base) } {
        Ok(number) => {
            let _ = OURS.set((number, width(sharper).to_bits()));
            follow();
            SHADOW_SHARPNESS.is_there(&format!("the sun's shadows near the eye have sharper edges ({sharper:.0} of 100: the sun counts as {:.1} times narrower)", 100f32.powf(sharper / 100.0)));
        }
        Err(e) => SHADOW_SHARPNESS.is_not(&e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn how_much_is_asked_for() {
        for (text, is) in [("1", USUAL), ("0", 0.0), ("-3", 0.0), ("20", 20.0), (" 40% ", 40.0), ("2", LEAST), ("100", MOST)] {
            assert_eq!(asks(text), Some(is), "{text}");
        }
        // These the switch's own rules read: on, off, or nothing.
        for text in ["", "on", "off", "nan", "inf", "much"] {
            assert_eq!(asks(text), None, "{text}");
        }
    }

    #[test]
    fn the_sun_gets_narrower_and_is_the_titles_with_nothing() {
        assert_eq!((SUN, width(0.0).to_bits()), (0.5f32.to_radians().to_bits(), SUN));
        assert!((width(MOST) * 10.0 - f32::from_bits(SUN)).abs() < 1e-7);
        assert!(width(LEAST) > width(USUAL) && width(USUAL) > width(MOST));
    }

    #[test]
    fn an_instruction_goes_to_its_number() {
        for site in AT {
            let code = reads(site, SUN_AT).unwrap();
            assert_eq!(code[..4], MULTIPLIES);
            assert_eq!((site + 8).wrapping_add_signed(i32::from_le_bytes(code[4..].try_into().unwrap()) as isize), SUN_AT);
        }
        assert_eq!(reads(0x1000, 0x1_0000_0000), None);
    }

    #[test]
    fn crisp_shadows_enables_usual_sharpness_unless_overridden() {
        assert_eq!(requested(None, false, false), 0.0);
        assert_eq!(requested(None, false, true), USUAL);
        assert_eq!(requested(Some("0"), false, true), 0.0);
        assert_eq!(requested(Some("off"), false, true), 0.0);
        assert_eq!(requested(Some("100%"), false, true), MOST);
        assert_eq!(requested(Some("20"), false, false), 20.0);
    }

    /// (No test of this program has the title's image, so nothing is in place here.)
    #[test]
    fn without_the_title_nothing_follows() {
        follow();
        assert!(OURS.get().is_none());
    }
}