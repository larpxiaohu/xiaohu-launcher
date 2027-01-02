//! What the pack for a Radeon takes for a program where the other packs take the base's own by hand or the converter's, each a group with a switch
//! (`xiaohu_native_shader::emit::radeon`). For every other card [`chosen`] gives what the base does.
//!
//! 1. **Rays with care** (`CURES`): the programs by hand that trace rays, in the form that lets no ray go nowhere (`careful_rays.hlsli`). Always, before any
//!    choice by speed: without it such cards stopped.
//! 2. **The converter** (`LONGER`): where a Radeon's own compiler makes more of the program by hand.
//! 3. **By hand for a Radeon** (`OWN`): the probes' light and the mask of the reflections.
//! 4. **What no Radeon has run yet** (`TEST`, off): four more programs that trace rays by the converter, and the light of the frames before.
//! 5. **Rays without boxes** (`NO_BOXES`, off): those of 1. that looked for boxes, too, told not to. The game's structures hold triangles alone.
//! 6. **Quick ones** (`QUICK`): programs by hand of the Coroq contributors (`shaders/radeon`), with their views at the registers the translation has them
//!    in, so they run with its binding data. They go before what is chosen otherwise ([`quick`]).
//!
//! **Not by Classic's translator.** It finds the rays in fifteen more programs, and a Radeon's compiler makes up to four tenths less of those than of the
//! ones by hand. But for the six where that is most it has no corners of the triangle a ray hit, and makes some up whose face looks back along the ray:
//! the programs by hand read the true ones, and light what the ray hit by its true face.
use std::sync::LazyLock;

use xiaohu_native_shader::HwStage;
use xiaohu_native_shader::emit::{self, HostShader, radeon};

use crate::ours::{self, Ours};

include!(concat!(env!("OUT_DIR"), "/radeon.rs"));
include!(concat!(env!("OUT_DIR"), "/radeon_quick.rs"));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Careful,
    /// The same, and its rays look for triangles alone. Only where the first looks for more.
    Boxless,
    Held,
    Classic,
}

struct Form {
    hash: u64,
    kind: Kind,
    code: &'static [u8],
}

/// A program of `shaders/radeon`.
struct Quick {
    hash: u64,
    /// The registers it takes its views from (`.tabled`).
    registers: &'static str,
    code: &'static [u8],
}

/// `translation` with the code of the quick program for `hash` in the place of its own; none where this card's pack takes none, or where the translation
/// shows something else at a register: the program would read one view as another.
pub(crate) fn quick(hash: u64, translation: impl FnOnce() -> Result<HostShader, String>) -> Option<HostShader> {
    let own = QUICK.iter().find(|q| q.hash == hash).filter(|_| radeon::has(radeon::QUICK))?;
    translation().and_then(|host| ours::at_registers(host, own.registers, own.code)).ok()
}

/// Whether this card's pack has a quick program for `hash`.
pub(crate) fn is_quick(hash: u64) -> bool {
    radeon::has(radeon::QUICK) && QUICK.iter().any(|q| q.hash == hash)
}

/// Each with what else is known of the program ([`Ours`]).
static FORMS: LazyLock<Vec<(Kind, Ours)>> = LazyLock::new(|| {
    forms(include_bytes!(concat!(env!("OUT_DIR"), "/radeon.bin"))).into_iter().filter_map(|f| Some((f.kind, ours::named(f.hash)?.with_code(f.code)))).collect()
});

/// Programs by hand that are longer in a Radeon's own code than the converter's. They were written for waves of 32 lanes, of which the console's
/// wave of 64 is two; a Radeon has the 64.
///
/// Not here though they are longer too: the tiles of the sun's shadows (`191ecaed66eea3b1`), whose program by hand here is less than half as long as the
/// converter's; the two filters of the lamps' shadows (`b1eb5db361c10621`, `c07823591d4c66c0`), which must have the same layout of the atlas as those
/// that write it (`emit/by_hash/code.rs`), and by the converter have the console's; and the water under lamps (`6f225b641c5b0708`), whose guards against
/// broken values are in the program by hand alone.
const LONGER: [u64; 5] = [ENDLESS, 0x1369_8681_2880_cead, 0x2561_af95_77c4_7289, 0x7c14_19b5_888b_6d38, 0xc418_3d3c_bee2_8e8e];

/// The first gather of the traced light: a cure too. By hand its last loop goes on for as long as its ray has candidates, and it is the program most
/// Radeons stopped in that another project has the drivers' reports of (20 of 42). The converter's ends such a loop.
const ENDLESS: u64 = 0x3592_426e_3e91_42d8;

/// The other programs with rays the converter knows (`emit/sites/table.rs`) that are longer by hand: with `TEST`.
const LONGER_RAYS: [u64; 4] = [0x0873_f80d_d84a_3c5c, 0x36f0_4a4e_d0ad_1d9b, 0xb58e_b3ca_6ee4_6427, 0xf22a_76fc_b967_ee59];

/// What takes the place of a program.
pub(crate) enum Chosen {
    /// What the base takes ([`ours::of`]).
    Base,
    ByHand(&'static Ours),
    /// The converter's; where it cannot make it, or not so that the renderer could bind it, the one by hand.
    Converted(Option<&'static Ours>),
}

fn form(hash: u64, kinds: &[Kind]) -> Option<&'static Ours> {
    FORMS.iter().find(|(kind, own)| own.hash == hash && kinds.contains(kind)).map(|f| &f.1)
}

/// Program `hash` with the care a Radeon's rays want, `boxless` where it has that form.
fn careful_form(hash: u64, boxless: bool) -> Option<&'static Ours> {
    boxless.then(|| form(hash, &[Kind::Boxless])).flatten().or_else(|| form(hash, &[Kind::Careful]))
}

/// What this card's pack has for program `hash` of `stage`.
pub(crate) fn chosen(hash: u64, stage: HwStage) -> Chosen {
    if emit::radeon().is_none() || stage != HwStage::Cs {
        return Chosen::Base;
    }
    // (On a card without rays the base's own form, whose rays all miss, is the right one.)
    let careful = if emit::host_ray_queries() && radeon::has(radeon::CURES) { careful_form(hash, radeon::has(radeon::NO_BOXES)) } else { None };
    let by_hand = || careful.or_else(|| ours::of(hash, stage));
    let longer = LONGER.contains(&hash) && radeon::has(radeon::LONGER) || LONGER_RAYS.contains(&hash) && radeon::has(radeon::TEST);
    if longer || hash == ENDLESS && radeon::has(radeon::CURES) {
        return Chosen::Converted(by_hand());
    }
    let own = [(radeon::OWN, Kind::Classic), (radeon::TEST, Kind::Held)].into_iter().filter(|own| radeon::has(own.0)).find_map(|own| form(hash, &[own.1]));
    careful.or(own).map_or(Chosen::Base, Chosen::ByHand)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn every_program_that_traces_has_a_careful_form_and_each_form_is_whole() {
        let careful: BTreeSet<u64> = FORMS.iter().filter(|f| f.0 == Kind::Careful).map(|f| f.1.hash).collect();
        let boxless: BTreeSet<u64> = FORMS.iter().filter(|f| f.0 == Kind::Boxless).map(|f| f.1.hash).collect();
        assert_eq!((careful.len(), boxless.len(), FORMS.len()), (64, 53, 64 + 53 + 4));
        assert_eq!(careful, ours::traced());
        assert!(FORMS.iter().all(|f| f.1.binds_what_the_base_does()), "one binds something else than the base's own");
    }

    #[test]
    fn a_program_without_boxes_is_another_and_only_when_asked_for() {
        for hash in ours::traced() {
            let (usual, boxless) = (form(hash, &[Kind::Careful]).expect("a careful form"), form(hash, &[Kind::Boxless]));
            assert!(std::ptr::eq(careful_form(hash, false).unwrap(), usual), "{hash:016x}");
            assert!(std::ptr::eq(careful_form(hash, true).unwrap(), boxless.unwrap_or(usual)), "{hash:016x}");
            assert!(boxless.is_none_or(|own| own.code != usual.code), "{hash:016x}: the compiler made the same of both");
        }
    }

    #[test]
    fn the_quick_programs_list_every_register_they_take() {
        assert_eq!(QUICK.len(), 7);
        for q in QUICK {
            assert!(!ours::traces(q.code));
            assert_eq!(ours::unlisted(q.registers, q.code), Ok(Vec::new()), "{:016x}", q.hash);
        }
        // (No Radeon is set here: nobody asks for the translation.)
        assert!(QUICK.iter().all(|q| quick(q.hash, || panic!("asked for")).is_none()));
    }

    #[test]
    fn the_lists_name_programs_by_hand_and_none_twice() {
        let longer: BTreeSet<u64> = LONGER.into_iter().chain(LONGER_RAYS).collect();
        assert_eq!(longer.len(), LONGER.len() + LONGER_RAYS.len());
        assert!(longer.iter().all(|&h| ours::named(h).is_some()));
        assert!(LONGER_RAYS.iter().chain([&ENDLESS]).all(|h| ours::traced().contains(h)));
        // (What shares the layout of the shadows' atlas stays by hand, all or none.)
        assert!([0xb1eb_5db3_61c1_0621, 0xc078_2359_1d4c_66c0].iter().all(|h| !longer.contains(h)));
    }
}
