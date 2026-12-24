//! `XIAOHU_CONSOLE_PACE` (off): one switch for five that let work nobody sees
//! run at the console's pace, 30 times a second, and not once a frame:
//! `XIAOHU_FACE_NET_HZ`, `XIAOHU_LIGHT_CHECK_HZ`, `XIAOHU_LIGHT_CACHE_HZ` and
//! `XIAOHU_WATER_UNSEEN_HZ` at 30, `XIAOHU_PUDDLE_MAP_HOLD` at 1. The menu's
//! "Console pace for hidden work". A switch of the five that is set itself,
//! `0` too, wins over it.

use std::sync::OnceLock;

/// What the four rates are with the switch on.
pub const HZ: &str = "30";
/// What the puddle map's switch is.
pub const HOLD: &str = "1";

/// Whether the switch is on. Read once.
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::asked_either("XIAOHU_CONSOLE_PACE", "VICTORY_CONSOLE_PACE")
            .unwrap_or(crate::menu_defaults::CONSOLE_PACE);
        if on {
            tracing::info!("console pace: hidden work at {HZ} a second where its own switch says nothing (XIAOHU_CONSOLE_PACE)");
        }
        on
    })
}

/// What one of the five is set to: by the first of its `names` that says
/// something, else `at_pace` with the switch on.
pub fn said(names: &[&str], at_pace: &str) -> Option<String> {
    said_in(names.iter().filter_map(|name| std::env::var(name).ok()), on(), at_pace)
}

fn said_in(mut set: impl Iterator<Item = String>, on: bool, at_pace: &str) -> Option<String> {
    set.find(|v| !v.trim().is_empty()).or_else(|| on.then(|| at_pace.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::{HZ, said_in};

    #[test]
    fn a_switch_set_by_hand_wins() {
        let said = |set: &[&str], on: bool| said_in(set.iter().map(|v| (*v).to_owned()), on, HZ);
        assert_eq!(said(&[], false), None);
        assert_eq!(said(&[" "], false), None);
        assert_eq!(said(&[], true).as_deref(), Some("30"));
        assert_eq!(said(&["", " "], true).as_deref(), Some("30"));
        for own in ["0", "22", "off"] {
            assert_eq!(said(&[own], true).as_deref(), Some(own));
            assert_eq!(said(&["", own], true).as_deref(), Some(own), "the alias");
            assert_eq!(said(&[own], false).as_deref(), Some(own));
        }
    }
}
