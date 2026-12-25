//! NVIDIA's cards that draw the title's world but have neither tensor nor ray tracing cores:
//! GeForce GTX 16 and what else is made of the same two chips (TU116, TU117).
//!
//! - Ray tracing: their driver offers DXR tier 1.0 at most, and every ray here is an inline ray
//!   query (tier 1.1). Asked for all the same, the translator put ray queries into the shaders,
//!   each of those pipelines was refused, and what stands in for the rays was off: no light where
//!   they fell. [`rays_stay_off`] has it stay off from the start, before any shader is keyed: the
//!   device, which knows its tier, is made too late for that.
//! - DLSS: NGX can offer nothing on them, so it is not started ([`no_tensor_cores`]).

/// NVIDIA's PCI vendor number.
const NVIDIA: u32 = 0x10DE;

/// Whether a card of this name is a GeForce GTX, of any generation.
fn is_gtx_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter_map(|word| word.strip_prefix("GTX"))
        .any(|rest| rest.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether the card has no tensor cores: by its number (TU117, TU116), else by its name (the few
/// GTX 16 made of the chip of an RTX 2060, and the generations before).
pub(crate) fn no_tensor_cores(vendor_id: u32, device_id: u32, name: Option<&str>) -> bool {
    vendor_id == NVIDIA
        && (matches!(device_id, 0x1F80..=0x1FFF | 0x2180..=0x21FF) || name.is_some_and(is_gtx_name))
}

/// Whether a card of this name can have DLSS: NVIDIA's that are no GTX. A card
/// nobody could name is taken for one, as the start always has.
pub fn may_have_dlss(name: Option<&str>) -> bool {
    name.is_none_or(|name| {
        let upper = name.to_ascii_uppercase();
        ["NVIDIA", "GEFORCE", "RTX", "QUADRO"]
            .iter()
            .any(|word| upper.contains(word))
            && !is_gtx_name(name)
    })
}

/// Whether ray tracing stays off on a card of this name, whatever was chosen
/// (`XIAOHU_RT_CARD_CHECK=0`: as chosen). Not under Wine: there the tier is that of another
/// translation layer, which may offer more than NVIDIA's driver for Windows.
pub fn rays_stay_off(name: Option<&str>) -> bool {
    name.is_some_and(is_gtx_name) && !crate::host::on_wine() && check_on()
}

/// [`rays_stay_off`] of the card this run takes.
pub fn rays_stay_off_here() -> bool {
    rays_stay_off(crate::dxgi::selected_adapter().map(|a| a.name.as_str()))
}

fn check_on() -> bool {
    xiaohu_core::switch::asked_either("XIAOHU_RT_CARD_CHECK", "VICTORY_RT_CARD_CHECK")
        .unwrap_or(true)
}

/// `ray_tracing` of `settings.ini` as it counts on this card: "on" is nothing where rays stay off.
pub fn ini_choice(choice: Option<String>) -> Option<String> {
    ini_choice_for(choice, rays_stay_off_here)
}

fn ini_choice_for(choice: Option<String>, stay_off: impl FnOnce() -> bool) -> Option<String> {
    let on = crate::hwrt_policy::parse_explicit_choice(choice.as_deref()) == Some(true);
    if on && stay_off() { None } else { choice }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_that_may_have_dlss_are_known_by_name() {
        for name in [
            "NVIDIA GeForce RTX 4070",
            "Quadro RTX 4000",
            "NVIDIA GeForce RTX 2060",
        ] {
            assert!(may_have_dlss(Some(name)), "{name}");
        }
        for name in [
            "NVIDIA GeForce GTX 1660",
            "AMD Radeon RX 6600",
            "Intel(R) Arc(TM) B580 Graphics",
        ] {
            assert!(!may_have_dlss(Some(name)), "{name}");
        }
        assert!(may_have_dlss(None));
    }

    #[test]
    fn gtx_cards_are_known_by_name() {
        for name in [
            "NVIDIA GeForce GTX 1650",
            "NVIDIA GeForce GTX 1660 Ti",
            "NVIDIA GeForce GTX 1660 SUPER",
            "NVIDIA GeForce GTX 1650 with Max-Q Design",
            "GeForce GTX1660",
            "NVIDIA GeForce GTX 1080 Ti",
        ] {
            assert!(is_gtx_name(name), "{name}");
        }
        for name in [
            "NVIDIA GeForce RTX 2060",
            "NVIDIA GeForce RTX 4070",
            "NVIDIA GeForce RTX 5060 Laptop GPU",
            "Quadro RTX 4000",
            "NVIDIA RTX 2000 Ada Generation",
            "AMD Radeon RX 6600",
            "Intel(R) Arc(TM) B580 Graphics",
            "",
        ] {
            assert!(!is_gtx_name(name), "{name}");
        }
    }

    #[test]
    fn no_card_with_tensor_cores_is_left_without_dlss() {
        for (device, name) in [
            (0x1F82, Some("NVIDIA GeForce GTX 1650")),
            (0x2184, Some("NVIDIA GeForce GTX 1660")),
            (0x21C4, None),
            (0x1F9F, Some("NVIDIA GeForce MX550")),
            (0x1F0A, Some("NVIDIA GeForce GTX 1650")),
        ] {
            assert!(no_tensor_cores(NVIDIA, device, name), "{device:#x}");
        }
        for (device, name) in [
            (0x1E04, "NVIDIA GeForce RTX 2080 Ti"),
            (0x1F08, "NVIDIA GeForce RTX 2060"),
            (0x1F15, "NVIDIA GeForce RTX 2060"),
            (0x1E30, "Quadro RTX 5000"),
            (0x25A7, "NVIDIA GeForce RTX 2050"),
            (0x2204, "NVIDIA GeForce RTX 3090"),
            (0x2786, "NVIDIA GeForce RTX 4070"),
            (0x2F04, "NVIDIA GeForce RTX 5070"),
        ] {
            assert!(!no_tensor_cores(NVIDIA, device, Some(name)), "{name}");
        }
        // Another vendor's number in the same range, and nothing known.
        assert!(!no_tensor_cores(0x1002, 0x2184, None));
        assert!(!no_tensor_cores(0, 0, None));
    }

    #[test]
    fn ray_tracing_in_settings_ini_counts_where_the_card_can() {
        let said = |word: &str| Some(word.to_owned());
        assert_eq!(ini_choice_for(said("on"), || true), None);
        assert_eq!(ini_choice_for(said("on"), || false), said("on"));
        // Off, default and nothing are not looked at further.
        for word in [said("off"), said("default"), None] {
            assert_eq!(
                ini_choice_for(word.clone(), || panic!("the card was asked")),
                word
            );
        }
    }
}
