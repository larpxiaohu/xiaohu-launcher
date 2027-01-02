//! Rows of the menu's own file that another part of this program answers at once: [`crate::rows`]' ("Memory" and "Advanced"), how the F3 panel looks,
//! how bright the interface is on a screen in HDR, and which pads are read. The menu's file keeps them, and they are said again when the program begins ([`begins`]).
use std::collections::BTreeMap;

use xiaohu_native_input::{dualsense, mnk, pads, ways};

use crate::panels::overlay;
use crate::rows::{self, Does};

/// Rows that are lines of `bindings.ini`, read when the program begins.
pub(crate) fn of_the_mouse(row: &str) -> bool {
    matches!(row, "native_mouse" | "menu_mouse")
}

/// Rows of [`ways`] that the menu's file keeps, not `controls.ini`.
fn of_the_ways(row: &str) -> bool {
    ways::is(row) && !matches!(row, "wheel_invert" | "mouse_linear_look" | "lmb_melee")
}

fn of_the_panel(row: &str) -> bool {
    matches!(row, "panel_corner" | "panel_opacity" | "panel_small_detail") || row.starts_with("stats_")
}

fn of_the_rows(row: &str) -> bool {
    rows::about(row).is_some_and(|r| matches!(r.does, Does::Now(_))) && rows::not_here(row).is_none()
}

pub(crate) fn is(row: &str) -> bool {
    of_the_rows(row)
        || of_the_panel(row)
        || of_the_mouse(row)
        || ways::is(row)
        || dualsense::is(row)
        || matches!(
            row,
            "generic_pads"
                | "hid_pads"
                | "hdr_paper_white"
                | "picture_contrast"
                | "picture_saturation"
                | "picture_highlights"
                | "picture_shadows"
                | "fine_hair"
                | "texture_nearest"
                | "texture_near"
        )
}

/// Why such a row cannot be changed.
pub(crate) fn why(row: &str) -> Option<&'static str> {
    match rows::about(row).map(|r| r.does) {
        Some(Does::Always(why) | Does::Nothing(why)) => Some(why),
        Some(Does::Now(_)) => rows::not_here(row),
        None => None,
    }
}

/// The variable that says it at the start and comes before the menu's file.
pub(crate) fn variable(row: &str) -> Option<&'static str> {
    rows::about(row).and_then(|r| r.var)
}

/// The value it has, where a key changes it too.
pub(crate) fn now(row: &str) -> Option<&'static str> {
    let said = |on| Some(if on { "1" } else { "0" });
    match row {
        "native_mouse" => said(mnk::native_aim()),
        "menu_mouse" => said(mnk::menu_mouse()),
        _ => rows::is(row),
    }
}

/// It has this value from now on. `false`: it is another's row.
pub(crate) fn set(row: &str, value: &str) -> bool {
    match row {
        "generic_pads" => pads::set_generic(value != "0"),
        "hid_pads" => pads::set_stadia(value != "0"),
        "hdr_paper_white" => crate::render::hdr::set_white(value),
        "picture_contrast" => crate::render::laid::set_contrast(value),
        "picture_saturation" => crate::render::laid::set_saturation(value),
        "picture_highlights" => crate::render::laid::set_highlights(value),
        "picture_shadows" => crate::render::laid::set_shadows(value),
        "fine_hair" => crate::render::hair::set(value != "0"),
        "texture_nearest" => crate::engine::set_nearest_choice(value),
        "texture_near" => crate::engine::set_near_choice(value),
        _ if of_the_mouse(row) => {
            let on = value != "0";
            if let Err(why) = if row == "native_mouse" { mnk::set_native_aim(on) } else { mnk::set_menu_mouse(on) } {
                tracing::warn!("menu: {row}: {why}");
            }
        }
        _ if of_the_ways(row) => return ways::say(row, value),
        _ if dualsense::is(row) => return dualsense::say(row, value),
        _ if of_the_rows(row) => return rows::set(row, value),
        _ if of_the_panel(row) => return overlay::set(row, value),
        _ => return false,
    }
    true
}

/// When the program begins: what the menu's file keeps, unless a variable says otherwise.
pub(crate) fn begins(kept: &BTreeMap<String, String>) {
    for o in super::super::extra::STARTS.iter().filter(|o| is(o.key) && !of_the_mouse(o.key)) {
        let outside = variable(o.key).or(o.first).and_then(|name| std::env::var(name).ok()).filter(|v| !v.is_empty());
        let said = outside.is_some();
        if let Some(value) = outside.filter(|_| ways::is(o.key)) {
            ways::say(o.key, &value);
        }
        if let Some(value) = kept.get(o.key).filter(|_| !said) {
            set(o.key, value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::extra::STARTS;
    use super::*;

    #[test]
    fn every_value_of_such_a_row_is_one_of_its_part() {
        for o in STARTS {
            let Some(Does::Now(values)) = rows::about(o.key).map(|r| r.does) else { continue };
            let mine: Vec<_> = o.values.iter().map(|v| v.0).collect();
            assert!(mine.iter().all(|v| values.contains(v)), "{}: {mine:?}, there {values:?}", o.key);
            assert_eq!(mine[0], values[0], "{}: what it is by itself", o.key);
        }
        for o in STARTS.iter().filter(|o| dualsense::is(o.key)) {
            assert!(o.values.iter().all(|v| dualsense::knows(o.key, v.0)), "{}", o.key);
        }
        assert!(STARTS.iter().filter(|o| dualsense::is(o.key)).count() == dualsense::rows().count());
        assert!(is("hdr_paper_white") && !is("hdr_max_nits"));
        assert!(is("stats_fps") && is("stats_gpu_temp") && why("relay").is_some() && !is("relay"));
    }
}
