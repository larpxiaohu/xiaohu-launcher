//! Rows of the menu that nothing in this program answers yet. They are there, in their places and dim, and say so when chosen: none pretends to work.
//! The texts here are keys of the language files; [`not_ready`] gives them in the language shown.
/// What such a row says.
pub(crate) const LATER: &str = "look.not_ready.later";

/// What a row says of a value this program does not have for it.
pub(crate) const NO_VALUE: &str = "look.not_ready.no_value";

use super::super::look::Item;
use super::super::{State, extra, lighting};

/// What the rows of Xiaohu Native's own controls say while TrueKeys has the keyboard and the mouse.
const TRUEKEYS: &str = "look.not_ready.truekeys";

/// Such a row. (Not the buttons' pictures: TrueKeys draws a controller's as that row says.)
fn of_xiaohu_natives_controls(item: Item) -> bool {
    match item {
        Item::Bind(_) | Item::KeybindPresets | Item::KeyboardDriving | Item::Profile => true,
        Item::Start(i) => matches!(
            extra::STARTS[i].key,
            "mouse_capture" | "native_mouse" | "lmb_melee" | "menu_mouse" | "wheel_invert" | "mouse_linear_look" | "wheel_sensitivity"
                | "map_drag_invert" | "map_drag_sensitivity" | "map_key_speed" | "wheel_hold" | "bindings_only" | "lt_strength" | "rt_strength" | "strength_step"
        ),
        _ => false,
    }
}

/// A row of the sticks' answer while its switch is off (`XIAOHU_NATIVE_STICKS`): it would change nothing.
fn of_sticks_that_are_off(item: Item) -> bool {
    matches!(item, Item::Start(i) if xiaohu_native_input::sticks::is(extra::STARTS[i].key)) && !xiaohu_native_input::sticks::on()
}

/// Whether the menu leaves the row out unless somebody looks for it: with TrueKeys, those of Xiaohu Native's own controls.
pub(in crate::panels::f1) fn left_out(item: Item) -> bool {
    of_sticks_that_are_off(item) || xiaohu_native_input::truekeys::on() && of_xiaohu_natives_controls(item)
}

/// Rows of the menu's own file that do what they say here: the menu's own, the figures of F9, and the mouse's.
const WORKS: &[&str] =
    &["perf_overlay", "panel_shown", "menu_layout", "menu_graphs", "menu_opens", "picture_preset", "sensitivity", "invert_y", "vehicle_auto_center", "gas_rise", "fly_keys", "cutscene_gate", "fg_keep_full", "fg_room", "fg_few_real_warn", "cutscene_bars", "view_notice", "view_key", "quiet_behind", "building_notice", "lt_strength", "rt_strength",
      "strength_step", "trigger_vibration_strength", "preload_workers", "ultrawide", "ultrawide_scale"];

/// Rows whose question this program does not have: what it always does.
const ALWAYS: &[(&str, &str)] = &[
    ("movie_gate", "look.not_ready.movie_gate"),
    ("chroma_scrub", "look.not_ready.chroma_scrub"),
    ("rain_range", "look.not_ready.rain_range"),
];

/// The value such a row has here, whatever the menu's file keeps for the classic game: it is shown in place of that one.
pub(in crate::panels::f1) fn has_here(row: &str) -> Option<&'static str> {
    match row {
        "movie_gate" | "rain_range" => Some("1"),
        _ => None,
    }
}

/// Why an option of the settings cannot be changed.
fn of_option(key: &str) -> &'static str {
    match key {
        "hud_placement" => "look.not_ready.hud_placement",
        "hud_scale" => "look.not_ready.hud_scale",
        _ => LATER,
    }
}

/// Why a row of the menu's own file cannot be changed.
fn why(row: &str) -> &'static str {
    if row == "fly_keys" && !xiaohu_native_input::truekeys::on() {
        return "look.not_ready.fly_keys_native";
    }
    if row == "fine_hair" {
        return if !super::begin::nvidia_draws() {
            "look.not_ready.fine_hair_card"
        } else {
            "look.not_ready.fine_hair_dlss"
        };
    }
    if row == "shorter_waits" {
        return extra::name("look.start.shorter_waits.card");
    }
    if row == "fps60" {
        return extra::name(if super::sixty::is_clever() { "advice.fps60.card_clever" } else { "advice.fps60.card" });
    }
    let always = ALWAYS.iter().find(|(of, _)| *of == row).map(|(_, why)| *why);
    always.or_else(|| super::at_once::why(row)).or_else(|| lighting::locked(row).then(|| lighting::locked_note(row).map(extra::name)).flatten()).unwrap_or(LATER)
}

/// Why a row does nothing in this program yet; none for one that works. The menu shows such a row dim, with this in place of its help, and changes
/// nothing.
pub(in crate::panels::f1) fn not_ready(s: &State, item: Item) -> Option<&'static str> {
    // (What is a text already stays as it is.)
    why_not(s, item).map(|why| xiaohu_native_core::i18n::said_whole(extra::name(why)))
}

fn why_not(s: &State, item: Item) -> Option<&'static str> {
    if of_sticks_that_are_off(item) {
        return Some(LATER);
    }
    if left_out(item) {
        return Some(TRUEKEYS);
    }
    let ready = match item {
        Item::Opt(o) if !s.opts[o].ready => return Some(of_option(s.opts[o].def.key)),
        Item::Opt(_) => true,
        Item::Start(i) if super::begin::NVIDIA_ALONE.contains(&extra::STARTS[i].key) && !super::begin::nvidia_draws() => return Some(extra::name("look.start.faster_rays.card")),
        Item::Start(i) if !start(extra::STARTS[i].key) => return Some(why(extra::STARTS[i].key)),
        Item::Start(_) | Item::Neural(_) => true,
        Item::Bind(control) => super::mouse::there_is(super::mouse::CONTROLS[control].key),
        Item::KeybindPresets | Item::Mnk | Item::PadMap | Item::PadFind | Item::PadBind(_) => true,
        Item::Export | Item::Import | Item::ExportControls | Item::ImportControls => true,
        Item::Restart(_) | Item::ExportSave | Item::ImportSave | Item::AddPlayer | Item::SwitchPlayer | Item::ZipLogs | Item::Benchmark | Item::Tune => true,
        Item::See | Item::Text | Item::Console | Item::KeyboardDriving | Item::Profile | Item::ResetControls | Item::ResetAll => true,
        Item::AutoDetect => true,
        // (Each as the row it stands for.)
        Item::Sharp | Item::Way | Item::Rays => return super::super::look::front::real(s, item).map_or(Some(LATER), |real| not_ready(s, real)),
        Item::Screen | Item::ToFront | Item::AllSettings => true,
        Item::MyProfiles => true,
        Item::Close | Item::SaveQuit | Item::SaveNow => true,
        Item::Mods(_) | Item::Mod(_) | Item::ModAdd | Item::ModAddFolder | Item::ModOpen | Item::ModTextures | Item::ModCost | Item::ModCompare => true,
    };
    (!ready).then_some(LATER)
}

/// The same for a row of the menu's own file.
pub(in crate::panels::f1) fn start(row: &str) -> bool {
    if row == "fly_keys" && !xiaohu_native_input::truekeys::on() {
        return false;
    }
    if row == "fine_hair" {
        return super::begin::nvidia_draws() && crate::render::upscaler::is_dlss();
    }
    if row == "shorter_waits" && !super::begin::waits_fit() {
        return false;
    }
    !lighting::locked(row) && (row != "fps60" || super::begin::sixty_fits()) && (WORKS.contains(&row) || row.starts_with("vibration_") || xiaohu_native_input::sticks::is(row) || super::at_once::is(row) || super::begin::has(row) || super::ours::is(row))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gunfire_feedback_row_is_ready_and_defaults_off() {
        let row = extra::STARTS.iter().find(|s| s.key == "vibration_gunfire").expect("vibration_gunfire row");
        assert_eq!(row.values[0].0, "0");
        assert!(start("vibration_gunfire"));
        assert_eq!(xiaohu_native_input::vibration::source_of("vibration_gunfire"), Some(xiaohu_native_input::vibration::Source::Gunfire));
    }

    /// Each has its row and its texts, its first value is the usual one, and every value is one the pad's part takes as it stands.
    #[test]
    fn the_sticks_rows_are_there_and_say_what_the_pads_part_knows() {
        use xiaohu_native_input::sticks;
        let rows: Vec<_> = extra::STARTS.iter().filter(|s| sticks::is(s.key)).collect();
        assert_eq!(rows.len(), 7);
        for row in rows {
            assert!(start(row.key) && !extra::from_next_start(row.key), "{}", row.key);
            assert_eq!(sticks::now(row.key).as_deref(), Some(row.values[0].0), "{}", row.key);
            for (value, _) in row.values.iter().rev() {
                assert_eq!(sticks::set(row.key, value).as_deref(), Some(*value), "{}", row.key);
            }
            for what in ["label", "about"] {
                let text = format!("look.start.{}.{what}", row.key);
                assert!(xiaohu_native_core::i18n::lookup(&text).is_some(), "{text}");
            }
        }
    }

    #[test]
    fn the_buttons_pictures_can_be_chosen_with_truekeys_too() {
        let of = |key: &str| of_xiaohu_natives_controls(Item::Start(extra::STARTS.iter().position(|s| s.key == key).expect("a row")));
        assert!(!of("prompts") && of("mouse_capture") && of("map_key_speed"));
    }
}
