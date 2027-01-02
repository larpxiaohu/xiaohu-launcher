//! Mistakes of the title's own that end nothing but show, or make it slow to answer. Each has a switch of its own
//! ([`Mend::switch`]). Every one compares all the code it goes by first and changes nothing when a byte differs; the game starts
//! without it then.
//!
//! - `script_rate`: without a limit for the frame rate scripts are told 1,000 frames a second, and wait too long.
//! - `first_move`: a thing just made counts as flown in from the middle of the map, and its shadow is dots.
//! - `hair_sun`: hair with the sun behind it glows through and through at the light quality the title starts with.
//! - `far_corners`: flowers and other small things near the player are gone for single frames, with the camera still too.
//! - `water_glass`: windows are black when they are seen from under water.
//! - `phone_light` (asked for): the eye forgets the dark or the light it had got used to when the phone is opened.
//! - `tree_fade` (asked for): a tree goes over from its flat picture to the real one within a few metres, which is seen as a jump.
//! - `timer_carry` (asked for): whole-millisecond timer steps drop each frame's fraction and run slow at high frame rates.
//! - `short_steps` (asked for): nine movements never step by less than a 30th to 120th of a second and run too fast above 60 fps.
//! - `sun_rays` (asked for): above Low the sun's ray-traced shadows may show a grid of dots beside moving cars.
//! - `real_time` (asked for): a frame shorter than the limit's length moves the game on by that whole length.
//! - `script_time` (asked for): scripts that count their own updates wait too short, or go too fast, above 30 frames a second.
//! - `lamp_maps` (asked for): with more than eight small lamps that throw shadows, one of them draws into a middle lamp's map.
//! - `far_car_shadows` (asked for): moving cars past ~12 m lose their sun shadow in cascades 2 and 3.
//!
//! `timer_carry`, `short_steps`, `real_time` and the real rate for scripts (`script_rate`) are what more than 60 frames a second need: [`OVER_60`] asks for all four.
//!
//! The findings are in `CREDITS.md`. Each was read again in the title here; the code is our own.

mod far_car_shadows;
mod far_corners;
mod first_move;
mod hair_sun;
mod lamp_maps;
mod phone_light;
mod real_time;
mod script_rate;
mod script_time;
mod short_steps;
mod sun_rays;
mod timer_carry;
mod tree_fade;
mod water_glass;

use xiaohu_native_loader::DetourError;

/// Code of the title's that a mend relies on or changes, and where it stands.
type Site = (usize, &'static [u8]);

struct Mend {
    switch: &'static str,
    /// In unless the switch says no; else only if it says yes.
    by_itself: bool,
    /// For the log.
    does: &'static str,
    sites: &'static [Site],
    /// Changes the title.
    ///
    /// # Safety
    /// The image is mapped at the address given for good, every site was just compared in it, and none of the title's code
    /// runs yet.
    place: unsafe fn(usize) -> Result<(), DetourError>,
}

const MENDS: &[Mend] = &[
    script_rate::MEND,
    first_move::MEND,
    hair_sun::MEND,
    far_corners::MEND,
    water_glass::MEND,
    phone_light::MEND,
    tree_fade::MEND,
    sun_rays::MEND,
    timer_carry::MEND,
    short_steps::MEND,
    real_time::MEND,
    script_time::MEND,
    lamp_maps::MEND,
    far_car_shadows::MEND,
];

/// Switch for the F1 row "Shadows under far cars".
pub(crate) const FAR_CAR_SHADOWS: &str = far_car_shadows::MEND.switch;

/// Asks for all that a rate above 60 frames a second needs, and for that rate where nobody chose one (`settings/by_screen.rs`). Of what it asks for each
/// has a switch of its own, which goes first.
const OVER_60: &str = "XIAOHU_NATIVE_OVER_60";
const FOR_OVER_60: [&str; 3] = [timer_carry::MEND.switch, short_steps::MEND.switch, real_time::MEND.switch];

/// Whether [`OVER_60`] asks for them.
pub(crate) fn over_60() -> bool {
    xiaohu_native_core::switch::on(OVER_60)
}

/// How often scripts asked for the frame rate, and what they were told last (nought: they did not ask).
pub(crate) fn scripts_asked() -> (u32, i32) {
    script_rate::so_far()
}

/// Whether `switch` is wanted: by itself if it says anything, else by `group`.
pub(super) fn own_or(switch: &str, group: &str) -> bool {
    let says = std::env::var_os(switch).is_some_and(|value| !value.to_string_lossy().trim().is_empty());
    xiaohu_native_core::switch::on(if says { switch } else { group })
}

/// Whether one of them is wanted: by its own `switch` if that says anything, else by [`OVER_60`].
fn for_over_60(switch: &str) -> bool {
    own_or(switch, OVER_60)
}

/// Puts in what is wanted. A line in the log for each.
///
/// # Safety
/// `base` is the mapped title image of the build known here ([`crate::title::BUILD`]), never unmapped; no title thread runs yet.
pub(super) unsafe fn install(base: usize) {
    for mend in MENDS {
        let Mend { switch, does, .. } = mend;
        let wanted = match () {
            () if mend.by_itself => !super::title_ends::left_out(switch),
            () if FOR_OVER_60.contains(switch) => for_over_60(switch),
            () if *switch == tree_fade::MEND.switch => own_or(switch, super::at_speed::BUNDLE) || super::far_detail::softer(switch),
            () => xiaohu_native_core::switch::on(switch),
        };
        if !wanted {
            tracing::info!("the engine: left as the title has it: {does} ({switch})");
            continue;
        }
        // SAFETY: inside the code of the retail image, by its hash.
        if let Some(at) = unsafe { other_code(base, mend.sites) } {
            tracing::warn!("the engine: title+{at:#x} is not the code expected, so it is not so that {does}");
            continue;
        }
        // SAFETY: the sites were just compared; no title thread runs yet, by contract.
        match unsafe { (mend.place)(base) } {
            Ok(()) => tracing::info!("the engine: {does} ({switch}=0: as the title has it)"),
            Err(e) => tracing::warn!("the engine: it is not so that {does}: {e}"),
        }
    }
}

/// The first of `sites` whose code is another in the image at `base`.
///
/// # Safety
/// The image is mapped at `base` and holds every site.
unsafe fn other_code(base: usize, sites: &[Site]) -> Option<usize> {
    let is = |&&(at, code): &&Site| {
        // SAFETY: inside the image, by contract.
        unsafe { std::slice::from_raw_parts(base.wrapping_add(at) as *const u8, code.len()) == code }
    };
    sites.iter().find(|site| !is(site)).map(|site| site.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_has_a_switch_of_its_own_and_code_to_compare() {
        for (n, mend) in MENDS.iter().enumerate() {
            assert!(mend.switch.starts_with("XIAOHU_NATIVE_") && !mend.sites.is_empty() && mend.sites.iter().all(|site| !site.1.is_empty()));
            assert!(MENDS[..n].iter().all(|other| other.switch != mend.switch));
        }
        // Those for more than 60 are in the list, and none of them is in by itself.
        assert!(FOR_OVER_60.iter().all(|switch| MENDS.iter().any(|mend| mend.switch == *switch && !mend.by_itself)));
    }

    #[test]
    fn trees_and_the_fade_in_come_with_the_bundles_alone() {
        for bundle in [super::super::at_speed::BUNDLE, super::super::far_detail::BUNDLE] {
            for switch in [tree_fade::MEND.switch, "XIAOHU_NATIVE_FADE_IN"] {
                if [switch, bundle].iter().all(|name| std::env::var_os(name).is_none()) {
                    assert!(!own_or(switch, bundle), "{switch}: nobody asked for it");
                }
            }
        }
    }

    #[test]
    fn one_other_byte_anywhere_leaves_the_title_alone() {
        static SITES: [Site; 2] = [(2, &[7, 8]), (9, &[5])];
        let mut image = [0u8; 16];
        image[2..4].copy_from_slice(&[7, 8]);
        image[9] = 5;
        // SAFETY: this test's own memory, which holds both.
        let other = |image: &[u8; 16]| unsafe { other_code(image.as_ptr() as usize, &SITES) };
        assert_eq!(other(&image), None);
        image[9] = 6;
        assert_eq!(other(&image), Some(9));
        image[3] = 0;
        assert_eq!(other(&image), Some(2));
    }
}
