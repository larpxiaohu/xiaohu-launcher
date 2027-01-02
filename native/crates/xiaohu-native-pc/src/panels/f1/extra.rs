//! The new look's rows for what the layer reads at its start from
//! elsewhere than the settings file: the start options kept in the menu's
//! own file (read by `xiaohu-native run` before the title starts, the environment
//! and the command line going first), and the mouse and camera lines of
//! `controls.ini` (read by `crate::panels::f1::base::modules::gameinput`).

use crate::panels::f1::base::ours;
use std::sync::{Mutex, OnceLock};

use super::State;
use super::menu;
use crate::panels::f1::base::modules::gameinput::mouse;

/// Where a start option is kept.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Store {
    /// The menu's own file, by its key.
    Menu,
    /// `controls.ini`, by its key.
    Controls,
}

/// A row the layer takes at its next start.
pub(super) struct Start {
    pub(super) key: &'static str,
    pub(super) store: Store,
    /// Its values as kept and the message key of each one's name (or the
    /// name itself when it has no key); the first is the default.
    pub(super) values: &'static [(&'static str, &'static str)],
    /// The variable or option of the command line that goes first.
    pub(super) first: Option<&'static str>,
}

const OFF_ON: &[(&str, &str)] = &[("0", "menu.choice.off"), ("1", "menu.choice.on")];
/// Who times the frames with Reflex (`crate::render::reflex`, `TIMING`).
const REFLEX_TIMING: &[(&str, &str)] = &[("0", "look.value.timing_nvidia"), ("1", "look.value.timing_more_fps")];
/// Photo Mode: off, on from the next start, and a choice that opens it now.
const PHOTO_MODE: &[(&str, &str)] = &[("0", "menu.choice.off"), ("1", "menu.choice.on"), (PHOTO_OPEN, "photo.choice.open")];
const PHOTO_OPEN: &str = "open";
/// Contrast, saturation, highlights and shadows of the picture: 100% changes nothing and stands first, and a step from it goes to a neighbour. (Below half and
/// above half as much again no picture is one to play with: no contrast at all is a grey screen.)
const GRADE_PCT: &[(&str, &str)] = &[
    ("100", "100%"), ("110", "110%"), ("120", "120%"), ("130", "130%"), ("140", "140%"), ("150", "150%"),
    ("50", "50%"), ("60", "60%"), ("70", "70%"), ("80", "80%"), ("90", "90%"),
];
/// The two steps of `base/extra_fps.rs`.
const EXTRA_FPS: &[(&str, &str)] = &[("0", "menu.choice.off"), ("1", "menu.choice.extra_faster"), ("2", "menu.choice.extra_fastest")];
/// The two sets of `settings/optimised.rs`.
const OPTIMISED: &[(&str, &str)] = &[("0", "menu.choice.off"), ("1", "menu.choice.optimised_all"), ("2", "menu.choice.optimised_small")];
/// Nearest / near texture overrides (`crate::engine::small`): follow Texture quality, or keep close bands sharper.
const TEXTURE_ZONE: &[(&str, &str)] = &[
    ("", "menu.choice.as_texture_quality"),
    ("0", "menu.choice.full"),
    ("1", "menu.choice.1_level_down"),
    ("2", "menu.choice.2_levels_down"),
];

/// The preload's worker counts the menu offers, auto first.
pub const PRELOAD_WORKERS: &[(&str, &str)] = &[
    ("", "menu.choice.auto"),
    ("1", "1"),
    ("2", "2"),
    ("4", "4"),
    ("6", "6"),
    ("8", "8"),
    ("12", "12"),
    ("16", "16"),
    ("24", "24"),
    ("32", "32"),
];
const ON_OFF: &[(&str, &str)] = &[("1", "menu.choice.on"), ("0", "menu.choice.off")];

/// How strong a DualSense's triggers are: 10 as on a PlayStation 5, 20 all the controller has.
const TRIGGER_STRENGTHS: &[(&str, &str)] = &[
    ("10", "10"), ("off", "menu.choice.off"), ("1", "1"), ("2", "2"), ("3", "3"), ("4", "4"), ("5", "5"), ("6", "6"), ("7", "7"), ("8", "8"), ("9", "9"),
    ("11", "11"), ("12", "12"), ("13", "13"), ("14", "14"), ("15", "15"), ("16", "16"), ("17", "17"), ("18", "18"), ("19", "19"), ("20", "20"),
];

/// The same for one trigger in one place.
const OWN_TRIGGER_STRENGTHS: &[(&str, &str)] = &[
    ("same", "look.intensity.follows"), ("off", "menu.choice.off"), ("1", "1"), ("2", "2"), ("3", "3"), ("4", "4"), ("5", "5"), ("6", "6"), ("7", "7"),
    ("8", "8"), ("9", "9"), ("10", "10"), ("11", "11"), ("12", "12"), ("13", "13"), ("14", "14"), ("15", "15"), ("16", "16"), ("17", "17"), ("18", "18"),
    ("19", "19"), ("20", "20"),
];

/// How far the camera turns, of what the controller does.
const GYRO_AIMS: &[(&str, &str)] = &[
    ("100", "100%"), ("off", "menu.choice.off"), ("25", "25%"), ("50", "50%"), ("75", "75%"), ("125", "125%"), ("150", "150%"), ("200", "200%"), ("250", "250%"),
    ("300", "300%"),
];

/// The same for a PlayStation pad, where nobody had it before: off.
const SONY_GYRO_AIMS: &[(&str, &str)] = &[
    ("off", "menu.choice.off"), ("25", "25%"), ("50", "50%"), ("75", "75%"), ("100", "100%"), ("125", "125%"), ("150", "150%"), ("200", "200%"), ("250", "250%"),
    ("300", "300%"),
];

/// The light bar's colour while one of the two people is played.
const OWN_LIGHTBARS: &[(&str, &str)] = &[
    ("same", "look.lightbar.follows"),
    ("blue", "look.lightbar.blue"),
    ("red", "look.lightbar.red"),
    ("amber", "look.lightbar.amber"),
    ("magenta", "look.lightbar.magenta"),
    ("green", "look.lightbar.green"),
    ("purple", "look.lightbar.purple"),
    ("white", "look.lightbar.white"),
];

/// What a swipe on the touchpad can press.
const SWIPES: [(&str, &str); 17] = [
    ("off", "menu.choice.off"),
    ("up", "look.padbind.button.up"),
    ("down", "look.padbind.button.down"),
    ("left", "look.padbind.button.left"),
    ("right", "look.padbind.button.right"),
    ("cross", "look.padbind.button.a"),
    ("circle", "look.padbind.button.b"),
    ("square", "look.padbind.button.x"),
    ("triangle", "look.padbind.button.y"),
    ("l1", "look.padbind.button.lb"),
    ("r1", "look.padbind.button.rb"),
    ("l2", "look.padbind.button.lt"),
    ("r2", "look.padbind.button.rt"),
    ("l3", "look.padbind.button.ls"),
    ("r3", "look.padbind.button.rs"),
    ("options", "look.padbind.button.menu"),
    ("touchpad", "look.padbind.button.touchpad"),
];

/// [`SWIPES`], what this one presses by itself first.
const fn swipes(by_itself: &str) -> [(&'static str, &'static str); 17] {
    let mut out = SWIPES;
    let mut at = 0;
    while !same(SWIPES[at].0, by_itself) {
        at += 1;
    }
    out[0] = SWIPES[at];
    let mut i = 0;
    while i < at {
        out[i + 1] = SWIPES[i];
        i += 1;
    }
    out
}

const fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// A row's text (`what`: "label" or "about"). Some rows share one, and where Xiaohu Native's classic way has a row that means another thing here, there is a
/// text for here.
pub(super) fn words(row: &str, what: &str) -> &'static str {
    let of = match (row, what) {
        ("ds_aim_trigger" | "ds_shoot_trigger" | "ds_brake_trigger" | "ds_gas_trigger", "about") => "ds_own_trigger",
        ("ds_lightbar_first" | "ds_lightbar_second", "about") => "ds_lightbar_own",
        ("ds_swipe_up" | "ds_swipe_down" | "ds_swipe_left" | "ds_swipe_right", "about") => "ds_swipe",
        ("fps60", "about") if super::base::sixty::is_clever() => "fps60_clever",
        ("second_queue", "about") if crate::engine::threads_async::by_itself() => "second_queue_here",
        // (Their texts end with what they are by themselves.)
        ("more_shaders", "about") if super::base::begin::by_itself(row) => "more_shaders_here",
        ("faster_rays", "about") if super::base::begin::by_itself(row) => "faster_rays_here",
        ("shorter_waits", "about") if super::base::begin::by_itself(row) => "shorter_waits_here",
        ("light_halves", "about") if super::base::begin::by_itself(row) => "light_halves_here",
        ("rayless_light", "about") if super::base::begin::by_itself(row) => "rayless_light_here",
        ("optimised", "about") if super::base::begin::by_itself(row) => "optimised_here",
        // (Its first step has only what is there for NVIDIA's cards.)
        ("extra_fps", "about") => match (super::base::begin::nvidia_draws(), super::base::begin::by_itself(row)) {
            (true, false) => row,
            (true, true) => "extra_fps_here",
            (false, false) => "extra_fps_other",
            (false, true) => "extra_fps_other_here",
        },
        // (The last run with it did not end well.)
        ("far_detail", "about") if crate::engine::threads_async::is_left_out(row) => "far_detail_left_out",
        ("ds_swipe_up_hold" | "ds_swipe_down_hold" | "ds_swipe_left_hold" | "ds_swipe_right_hold", "about") => "ds_swipe_hold",
        _ => row,
    };
    let there = |end: &str| crate::panels::f1::base::core::i18n::lookup(&format!("look.start.{of}.{what}{end}"));
    there(".native").or_else(|| there("")).unwrap_or("?")
}

/// Rows that only Expert shows, or the page of the controls would be a long one for everybody.
pub(super) const FINE: &[&str] = &[
    "ds_aim_trigger", "ds_shoot_trigger", "ds_brake_trigger", "ds_gas_trigger", "ds_stiffness", "ds_lightbar_first", "ds_lightbar_second", "ds_phone",
    "ds_police_radio", "ds_touch_speed", "ds_touch_invert", "ds_swipe_up", "ds_swipe_down", "ds_swipe_left", "ds_swipe_right", "ds_swipe_up_hold",
    "ds_swipe_down_hold", "ds_swipe_left_hold", "ds_swipe_right_hold",
];

/// A part of the stats panel: shown (the default) or hidden.
const SHOWN_HIDDEN: &[(&str, &str)] = &[("1", "look.value.shown"), ("0", "look.value.hidden")];
/// ... for what Classic's panel does not have.
const HIDDEN_SHOWN: &[(&str, &str)] = &[("0", "look.value.hidden"), ("1", "look.value.shown")];
/// Xiaohu Native's stages of a renderer switch (F1 > Advanced): 2 first, its default.
const STAGES: &[(&str, &str)] = &[("2", "2"), ("1", "1"), ("0", "look.advanced.stage_off")];

/// MAP KEY SPEED's values (`XIAOHU_NATIVE_KEY_STICK_MENU`): the default (0.5) first.
pub const MAP_KEY_SPEEDS: &[(&str, &str)] = &[
    ("", "look.map_key_speed.default"),
    ("0.25", "0.25"),
    ("0.4", "0.4"),
    ("0.75", "0.75"),
    ("1", "look.map_key_speed.full"),
];

/// KEY PRESS STRENGTH's values for LT and RT (`gameinput::strength`, percent): every
/// whole percent, full (100, as before) first.
const KEY_STRENGTHS: &[(&str, &str)] = &[
    ("100", "100%"), ("99", "99%"), ("98", "98%"), ("97", "97%"), ("96", "96%"), ("95", "95%"), ("94", "94%"), ("93", "93%"), ("92", "92%"), ("91", "91%"),
    ("90", "90%"), ("89", "89%"), ("88", "88%"), ("87", "87%"), ("86", "86%"), ("85", "85%"), ("84", "84%"), ("83", "83%"), ("82", "82%"), ("81", "81%"),
    ("80", "80%"), ("79", "79%"), ("78", "78%"), ("77", "77%"), ("76", "76%"), ("75", "75%"), ("74", "74%"), ("73", "73%"), ("72", "72%"), ("71", "71%"),
    ("70", "70%"), ("69", "69%"), ("68", "68%"), ("67", "67%"), ("66", "66%"), ("65", "65%"), ("64", "64%"), ("63", "63%"), ("62", "62%"), ("61", "61%"),
    ("60", "60%"), ("59", "59%"), ("58", "58%"), ("57", "57%"), ("56", "56%"), ("55", "55%"), ("54", "54%"), ("53", "53%"), ("52", "52%"), ("51", "51%"),
    ("50", "50%"), ("49", "49%"), ("48", "48%"), ("47", "47%"), ("46", "46%"), ("45", "45%"), ("44", "44%"), ("43", "43%"), ("42", "42%"), ("41", "41%"),
    ("40", "40%"), ("39", "39%"), ("38", "38%"), ("37", "37%"), ("36", "36%"), ("35", "35%"), ("34", "34%"), ("33", "33%"), ("32", "32%"), ("31", "31%"),
    ("30", "30%"), ("29", "29%"), ("28", "28%"), ("27", "27%"), ("26", "26%"), ("25", "25%"), ("24", "24%"), ("23", "23%"), ("22", "22%"), ("21", "21%"),
    ("20", "20%"), ("19", "19%"), ("18", "18%"), ("17", "17%"), ("16", "16%"), ("15", "15%"), ("14", "14%"), ("13", "13%"), ("12", "12%"), ("11", "11%"),
    ("10", "10%"), ("9", "9%"), ("8", "8%"), ("7", "7%"), ("6", "6%"), ("5", "5%"), ("4", "4%"), ("3", "3%"), ("2", "2%"), ("1", "1%"),
];

/// VIBRATION's strengths (`gameinput::vibration`, percent): every whole percent,
/// full (100, as before) first, down to 0 (none).
const VIBRATION_STRENGTHS: &[(&str, &str)] = &[
    ("100", "100%"), ("99", "99%"), ("98", "98%"), ("97", "97%"), ("96", "96%"), ("95", "95%"), ("94", "94%"), ("93", "93%"), ("92", "92%"), ("91", "91%"),
    ("90", "90%"), ("89", "89%"), ("88", "88%"), ("87", "87%"), ("86", "86%"), ("85", "85%"), ("84", "84%"), ("83", "83%"), ("82", "82%"), ("81", "81%"),
    ("80", "80%"), ("79", "79%"), ("78", "78%"), ("77", "77%"), ("76", "76%"), ("75", "75%"), ("74", "74%"), ("73", "73%"), ("72", "72%"), ("71", "71%"),
    ("70", "70%"), ("69", "69%"), ("68", "68%"), ("67", "67%"), ("66", "66%"), ("65", "65%"), ("64", "64%"), ("63", "63%"), ("62", "62%"), ("61", "61%"),
    ("60", "60%"), ("59", "59%"), ("58", "58%"), ("57", "57%"), ("56", "56%"), ("55", "55%"), ("54", "54%"), ("53", "53%"), ("52", "52%"), ("51", "51%"),
    ("50", "50%"), ("49", "49%"), ("48", "48%"), ("47", "47%"), ("46", "46%"), ("45", "45%"), ("44", "44%"), ("43", "43%"), ("42", "42%"), ("41", "41%"),
    ("40", "40%"), ("39", "39%"), ("38", "38%"), ("37", "37%"), ("36", "36%"), ("35", "35%"), ("34", "34%"), ("33", "33%"), ("32", "32%"), ("31", "31%"),
    ("30", "30%"), ("29", "29%"), ("28", "28%"), ("27", "27%"), ("26", "26%"), ("25", "25%"), ("24", "24%"), ("23", "23%"), ("22", "22%"), ("21", "21%"),
    ("20", "20%"), ("19", "19%"), ("18", "18%"), ("17", "17%"), ("16", "16%"), ("15", "15%"), ("14", "14%"), ("13", "13%"), ("12", "12%"), ("11", "11%"),
    ("10", "10%"), ("9", "9%"), ("8", "8%"), ("7", "7%"), ("6", "6%"), ("5", "5%"), ("4", "4%"), ("3", "3%"), ("2", "2%"), ("1", "1%"),
    ("0", "0%"),
];

/// How a pad's sticks and triggers answer (`xiaohu_native_input::sticks`), as it is first: the values of Classic's rows.
const STICK_DEAD: &[(&str, &str)] =
    &[("0", "menu.choice.off"), ("2", "2%"), ("5", "5%"), ("8", "8%"), ("10", "10%"), ("15", "15%"), ("20", "20%"), ("25", "25%"), ("30", "30%")];
const TRIGGER_DEAD: &[(&str, &str)] = &[("0", "menu.choice.off"), ("5", "5%"), ("10", "10%"), ("15", "15%"), ("20", "20%"), ("30", "30%")];
const STICK_SENSITIVITY: &[(&str, &str)] = &[
    ("100", "100%"), ("50", "50%"), ("60", "60%"), ("70", "70%"), ("80", "80%"), ("90", "90%"), ("110", "110%"), ("120", "120%"), ("130", "130%"),
    ("150", "150%"), ("200", "200%"),
];
const STICK_CURVE: &[(&str, &str)] = &[("linear", "menu.choice.linear"), ("quadratic", "menu.choice.quadratic")];

/// The step keys' steps: 5 % (the default) first.
const STRENGTH_STEPS: &[(&str, &str)] = &[("5", "5%"), ("1", "1%"), ("2", "2%"), ("10", "10%"), ("20", "20%"), ("25", "25%")];

/// Xiaohu Native's PRESETS row (`super::picture`): CUSTOM, then from the most
/// frames to the best picture, and after those the one that aims at a PS5 Pro.
const PICTURE_PRESETS: &[(&str, &str)] = &[
    ("custom", "look.start.picture_preset.custom"),
    ("ultra", "look.start.picture_preset.ultra"),
    ("low", "look.start.picture_preset.low"),
    ("medium", "look.start.picture_preset.medium"),
    ("high", "look.start.picture_preset.high"),
    ("veryhigh", "look.start.picture_preset.veryhigh"),
    ("max", "look.start.picture_preset.max"),
    ("pro", "look.start.picture_preset.pro"),
    ("photo", "look.start.picture_preset.photo"),
];

/// Xiaohu Native's TEXTURE LOD BIAS values (`crate::panels::f1::base::gpu::mip_bias`): off (the
/// title's own), NVIDIA's advice for the upscaler, its softer form, or an
/// offset.
const MIP_BIASES: &[(&str, &str)] = &[
    ("", "menu.choice.off"),
    ("auto", "look.start.mip_bias.auto"),
    ("auto-soft", "look.start.mip_bias.auto_soft"),
    ("-3", "-3.00"),
    ("-2.75", "-2.75"),
    ("-2.5", "-2.50"),
    ("-2.25", "-2.25"),
    ("-2", "-2.00"),
    ("-1.75", "-1.75"),
    ("-1.5", "-1.50"),
    ("-1.25", "-1.25"),
    ("-1", "-1.00"),
    ("-0.75", "-0.75"),
    ("-0.5", "-0.50"),
    ("-0.25", "-0.25"),
    ("0", "0.00"),
    ("0.25", "+0.25"),
    ("0.5", "+0.50"),
    ("0.75", "+0.75"),
    ("1", "+1.00"),
];

/// Xiaohu Native's SCREEN EFFECTS rows: the effect shown (`1`) or left out (`0`,
/// as Xiaohu Native's play defaults have each); `xiaohu-native run` sets the effect's
/// `XIAOHU_NATIVE_NO_...` switch from it.
const EFFECT: &[(&str, &str)] = &[("0", "menu.choice.off"), ("1", "menu.choice.on")];
/// The switch of the row "Film grain": `1` leaves the engine's noise out (`crate::engine::effects`).
pub(super) const FILM_GRAIN: &str = "XIAOHU_NATIVE_NO_FILM_GRAIN";
/// Depth of field: off, cutscenes only, or on.
const DEPTH_OF_FIELD: &[(&str, &str)] = &[("0", "menu.choice.off"), ("cutscenes", "look.start.depth_of_field.cutscenes"), ("1", "menu.choice.on")];

/// Every start option, by its key in `LAYOUT` (`+key`).
pub(super) const STARTS: &[Start] = &[
    Start {
        key: "vehicle_auto_center",
        store: Store::Controls,
        values: &[("1", "menu.choice.on"), ("auto", "menu.choice.auto"), ("0", "menu.choice.off")],
        first: Some("XIAOHU_NATIVE_VEHICLE_AUTO_CENTER"),
    },
    Start {
        key: "gas_rise",
        store: Store::Controls,
        values: &[("0", "menu.choice.off"), ("250", "0.25 s"), ("500", "0.5 s"), ("750", "0.75 s"), ("1000", "1 s"), ("1500", "1.5 s"), ("2000", "2 s")],
        first: None,
    },
    Start {
        key: "fly_keys",
        store: Store::Controls,
        values: &[("numpad", "look.start.fly_keys.numpad"), ("arrows", "look.start.fly_keys.arrows")],
        first: None,
    },
    Start {
        key: "sensitivity",
        store: Store::Controls,
        values: &[("1", "1"), ("0.25", "0.25"), ("0.5", "0.5"), ("0.75", "0.75"), ("1.25", "1.25"), ("1.5", "1.5"), ("2", "2"), ("3", "3")],
        first: Some("XIAOHU_NATIVE_MOUSE_SENS"),
    },
    Start { key: "invert_y", store: Store::Controls, values: OFF_ON, first: Some("XIAOHU_NATIVE_MOUSE_INVERT_Y") },
    // KEY PRESS STRENGTH (live, kept in `controls.ini`): how hard keys press LT and RT.
    Start { key: "lt_strength", store: Store::Controls, values: KEY_STRENGTHS, first: None },
    Start { key: "rt_strength", store: Store::Controls, values: KEY_STRENGTHS, first: None },
    Start { key: "strength_step", store: Store::Controls, values: STRENGTH_STEPS, first: None },
    // VIBRATION (live, kept in `controls.ini`): the motors' strengths and the
    // switches of what makes the pads vibrate (`gameinput::vibration`).
    Start { key: "vibration_strength", store: Store::Controls, values: VIBRATION_STRENGTHS, first: None },
    Start { key: "trigger_vibration_strength", store: Store::Controls, values: VIBRATION_STRENGTHS, first: None },
    Start { key: "vibration_game", store: Store::Controls, values: ON_OFF, first: None },
    Start { key: "vibration_braking", store: Store::Controls, values: ON_OFF, first: None },
    Start { key: "vibration_traction", store: Store::Controls, values: ON_OFF, first: None },
    Start { key: "vibration_shifts", store: Store::Controls, values: ON_OFF, first: None },
    Start { key: "vibration_damage", store: Store::Controls, values: ON_OFF, first: None },
    Start { key: "vibration_crashes", store: Store::Controls, values: ON_OFF, first: None },
    Start { key: "vibration_landings", store: Store::Controls, values: ON_OFF, first: None },
    Start { key: "vibration_gunfire", store: Store::Controls, values: OFF_ON, first: None },
    // How a pad's sticks and triggers answer (live, kept in `controls.ini`; left out without `XIAOHU_NATIVE_STICKS`).
    Start { key: "pad_left_dead", store: Store::Controls, values: STICK_DEAD, first: None },
    Start { key: "pad_left_sens", store: Store::Controls, values: STICK_SENSITIVITY, first: None },
    Start { key: "pad_left_curve", store: Store::Controls, values: STICK_CURVE, first: None },
    Start { key: "pad_right_dead", store: Store::Controls, values: STICK_DEAD, first: None },
    Start { key: "pad_right_sens", store: Store::Controls, values: STICK_SENSITIVITY, first: None },
    Start { key: "pad_right_curve", store: Store::Controls, values: STICK_CURVE, first: None },
    Start { key: "pad_trigger_dead", store: Store::Controls, values: TRIGGER_DEAD, first: None },
    Start { key: "wheel_invert", store: Store::Controls, values: OFF_ON, first: Some("XIAOHU_NATIVE_WHEEL_SCROLL_INVERT") },
    // No stick acceleration for mouse (live): `crate::mousehook::linearlook`.
    Start { key: "mouse_linear_look", store: Store::Controls, values: ON_OFF, first: Some("XIAOHU_NATIVE_MOUSE_LINEAR_LOOK") },
    Start {
        key: "lmb_melee",
        store: Store::Controls,
        values: &[("0", "menu.choice.off"), ("b", "B"), ("x", "X"), ("1", "X + RT")],
        first: Some("XIAOHU_NATIVE_LMB_MELEE"),
    },
    Start {
        key: "controls",
        store: Store::Menu,
        values: &[
            ("auto", "menu.choice.auto"),
            ("mnk", "look.controls.mnk"),
            ("pad", "look.controls.pad"),
            // Xiaohu Native's DUALSENSE (NATIVE): pads only, PlayStation pads read
            // beside XInput's and their prompts (`xiaohu-native run`).
            ("dualsense", "look.controls.dualsense"),
        ],
        first: Some("XIAOHU_NATIVE_CONTROLS"),
    },
    Start {
        key: "prompts",
        store: Store::Menu,
        values: &[
            ("auto", "menu.choice.auto"),
            ("nomouse", "look.prompts.no_mouse"),
            ("xbox", "Xbox"),
            ("playstation", "PlayStation"),
            ("nintendo", "Nintendo"),
            ("keys", "look.prompts.keys"),
        ],
        first: Some("XIAOHU_NATIVE_PROMPTS"),
    },
    Start {
        key: "ds_triggers",
        store: Store::Menu,
        values: &[("auto", "menu.choice.auto"), ("1", "menu.choice.on"), ("0", "menu.choice.off")],
        first: Some("XIAOHU_NATIVE_DS_TRIGGERS"),
    },
    Start { key: "ds_link", store: Store::Menu, values: &[("auto", "menu.choice.auto"), ("bluetooth", "Bluetooth"), ("usb", "USB")], first: Some("XIAOHU_NATIVE_DS_LINK") },
    Start { key: "ds_trigger_strength", store: Store::Menu, values: TRIGGER_STRENGTHS, first: Some("XIAOHU_NATIVE_DS_TRIGGER_STRENGTH") },
    Start { key: "ds_aim_trigger", store: Store::Menu, values: OWN_TRIGGER_STRENGTHS, first: None },
    Start { key: "ds_shoot_trigger", store: Store::Menu, values: OWN_TRIGGER_STRENGTHS, first: None },
    Start { key: "ds_brake_trigger", store: Store::Menu, values: OWN_TRIGGER_STRENGTHS, first: None },
    Start { key: "ds_gas_trigger", store: Store::Menu, values: OWN_TRIGGER_STRENGTHS, first: None },
    Start { key: "ds_stiffness", store: Store::Menu, values: &[("off", "menu.choice.off"), ("1", "1"), ("2", "2"), ("3", "3"), ("4", "4"), ("5", "5"), ("6", "6"), ("7", "7"), ("8", "8"), ("9", "9"), ("10", "10")], first: None },
    Start { key: "ds_speed_limiter", store: Store::Menu, values: OFF_ON, first: None },
    Start {
        key: "ds_lightbar",
        store: Store::Menu,
        values: &[
            ("dynamic", "look.lightbar.dynamic"),
            ("off", "menu.choice.off"),
            ("blue", "look.lightbar.blue"),
            ("red", "look.lightbar.red"),
            ("amber", "look.lightbar.amber"),
            ("magenta", "look.lightbar.magenta"),
            ("green", "look.lightbar.green"),
            ("purple", "look.lightbar.purple"),
            ("white", "look.lightbar.white"),
        ],
        first: Some("XIAOHU_NATIVE_DS_LIGHTBAR"),
    },
    Start { key: "ds_lightbar_first", store: Store::Menu, values: OWN_LIGHTBARS, first: None },
    Start { key: "ds_lightbar_second", store: Store::Menu, values: OWN_LIGHTBARS, first: None },
    Start { key: "ds_police_lights", store: Store::Menu, values: ON_OFF, first: None },
    Start { key: "ds_wanted_stars", store: Store::Menu, values: OFF_ON, first: None },
    Start {
        key: "ds_haptics",
        store: Store::Menu,
        values: &[("auto", "menu.choice.auto"), ("1", "menu.choice.on"), ("0", "menu.choice.off")],
        first: Some("XIAOHU_NATIVE_DS_HAPTICS"),
    },
    Start {
        key: "ds_haptics_boost",
        store: Store::Menu,
        values: &[
            ("off", "menu.choice.off"),
            ("low", "menu.choice.low"),
            ("medium", "menu.choice.medium"),
            ("high", "menu.choice.high"),
            ("max", "look.intensity.max"),
        ],
        first: None,
    },
    Start {
        key: "ds_speaker",
        store: Store::Menu,
        values: &[("pad", "look.speaker.pad"), ("both", "look.speaker.both"), ("0", "look.speaker.main")],
        first: Some("XIAOHU_NATIVE_DS_SPEAKER"),
    },
    Start {
        key: "ds_speaker_volume",
        store: Store::Menu,
        values: &[
            ("100", "100%"),
            ("90", "90%"),
            ("80", "80%"),
            ("70", "70%"),
            ("60", "60%"),
            ("50", "50%"),
            ("40", "40%"),
            ("30", "30%"),
            ("20", "20%"),
            ("10", "10%"),
        ],
        first: Some("XIAOHU_NATIVE_DS_SPEAKER_VOLUME"),
    },
    Start { key: "ds_phone", store: Store::Menu, values: ON_OFF, first: None },
    Start { key: "ds_police_radio", store: Store::Menu, values: ON_OFF, first: None },
    Start { key: "ds_mute_button", store: Store::Menu, values: OFF_ON, first: None },
    Start { key: "ds_touchpad", store: Store::Menu, values: &[("1", "look.touchpad.both"), ("map", "look.touchpad.map"), ("swipes", "look.touchpad.swipes"), ("0", "menu.choice.off")], first: Some("XIAOHU_NATIVE_DS_TOUCHPAD") },
    Start { key: "ds_touch_speed", store: Store::Menu, values: &[("5", "5"), ("1", "1"), ("2", "2"), ("3", "3"), ("4", "4"), ("6", "6"), ("7", "7"), ("8", "8"), ("9", "9"), ("10", "10")], first: None },
    Start { key: "ds_touch_invert", store: Store::Menu, values: OFF_ON, first: None },
    Start { key: "ds_swipe_up", store: Store::Menu, values: &swipes("up"), first: None },
    Start { key: "ds_swipe_down", store: Store::Menu, values: &swipes("down"), first: None },
    Start { key: "ds_swipe_left", store: Store::Menu, values: &swipes("left"), first: None },
    Start { key: "ds_swipe_right", store: Store::Menu, values: &swipes("right"), first: None },
    Start { key: "ds_swipe_up_hold", store: Store::Menu, values: &swipes("off"), first: None },
    Start { key: "ds_swipe_down_hold", store: Store::Menu, values: &swipes("off"), first: None },
    Start { key: "ds_swipe_left_hold", store: Store::Menu, values: &swipes("off"), first: None },
    Start { key: "ds_swipe_right_hold", store: Store::Menu, values: &swipes("off"), first: None },
    Start { key: "sc_haptics", store: Store::Menu, values: ON_OFF, first: None },
    Start { key: "sc_gyro", store: Store::Menu, values: GYRO_AIMS, first: None },
    Start { key: "ds_gyro", store: Store::Menu, values: SONY_GYRO_AIMS, first: None },
    // Automatic (nothing kept): Xiaohu Native's own path; Streamline only by name (`crate::render::streamline`). Xiaohu Native's path is kept as `xiaohu-native`, not as the
    // variable's `ngx`: older builds showed and exported `ngx` as the row's default while the
    // automatic pick ran (`super::share`).
    Start {
        key: "fg_backend",
        store: Store::Menu,
        values: &[("auto", "menu.choice.auto"), ("xiaohu-native", "look.fg_backend.xiaohu_native"), ("streamline", "Streamline")],
        first: Some("XIAOHU_NATIVE_FG_BACKEND"),
    },
    Start {
        key: "perf_overlay",
        store: Store::Menu,
        values: &[("0", "menu.choice.off"), ("mini", "look.perf.small"), ("1", "look.perf.medium")],
        first: Some("XIAOHU_NATIVE_PERF_OVERLAY"),
    },
    Start { key: "advisor", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_NO_ADVISOR") },
    Start {
        key: "panel_shown",
        store: Store::Menu,
        values: &[("0", "menu.choice.off"), ("mini", "look.perf.small"), ("1", "look.perf.medium")],
        first: None,
    },
    Start {
        key: "panel_scale",
        store: Store::Menu,
        values: &[("50", "50%"), ("60", "60%"), ("70", "70%"), ("80", "80%"), ("90", "90%"), ("100", "100%"), ("110", "110%"), ("120", "120%"), ("130", "130%"), ("140", "140%"), ("150", "150%")],
        first: Some("XIAOHU_NATIVE_PANEL_SCALE"),
    },
    Start {
        key: "panel_corner",
        store: Store::Menu,
        values: &[
            ("top-left", "look.corner.top_left"),
            ("top-right", "look.corner.top_right"),
            ("bottom-left", "look.corner.bottom_left"),
            ("bottom-right", "look.corner.bottom_right"),
        ],
        first: Some("XIAOHU_NATIVE_PANEL_CORNER"),
    },
    Start {
        key: "panel_opacity",
        store: Store::Menu,
        values: &[("100", "100%"), ("0", "0%"), ("25", "25%"), ("50", "50%"), ("75", "75%")],
        first: Some("XIAOHU_NATIVE_PANEL_OPACITY"),
    },
    Start {
        key: "panel_color",
        store: Store::Menu,
        values: &[("black", "look.color.black"), ("plum", "look.color.plum"), ("graphite", "look.color.graphite"), ("navy", "look.color.navy"), ("petrol", "look.color.petrol"), ("forest", "look.color.forest"), ("wine", "look.color.wine"), ("violet", "look.color.violet"), ("brown", "look.color.brown"), ("midnight", "look.color.midnight")],
        first: Some("XIAOHU_NATIVE_PANEL_COLOR"),
    },
    Start { key: "panel_small_detail", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_PANEL_SMALL_DETAIL") },
    Start {
        key: "display_mode",
        store: Store::Menu,
        values: &[("windowed", "look.display.windowed"), ("borderless", "look.display.borderless")],
        first: Some("XIAOHU_NATIVE_DISPLAY_MODE"),
    },
    Start { key: "stretch", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_STRETCH") },
    // F1 > Display and info > Output: the black bars beside the pause menu and map on a wide
    // output (`crate::panels::f1::base::gpu::planes`), at once.
    Start { key: "pause_bars", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_PAUSE_BARS") },
    // The title's own bars above and below cutscenes (`crate::mousehook::cutscene_bars_tick`).
    Start { key: "cutscene_bars", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_CUTSCENE_BARS") },
    // Xiaohu Native F1 rows whose code the base already has.
    Start {
        key: "dlss_preset",
        store: Store::Menu,
        values: &[("default", "look.dlss_preset.default"), ("faster", "look.dlss_preset.faster"), ("sharper", "look.dlss_preset.sharper"), ("k", "K"), ("j", "J"), ("m", "M"), ("l", "L"), ("e", "E")],
        first: Some("XIAOHU_NATIVE_DLSS_PRESET"),
    },
    Start { key: "hdr", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_HDR") },
    // F1 > Display and info > Output: HDR's paper white (menus and HUD) and peak brightness,
    // `XIAOHU_NATIVE_HDR_PAPER_WHITE` / `XIAOHU_NATIVE_HDR_MAX_NITS` (`crate::render::hdr`): the first at once, the second from the next start.
    Start {
        key: "hdr_paper_white",
        store: Store::Menu,
        values: &[("150", "look.nits.150"), ("80", "look.nits.80"), ("100", "look.nits.100"), ("120", "look.nits.120"), ("200", "look.nits.200"), ("250", "look.nits.250"), ("300", "look.nits.300"), ("400", "look.nits.400"), ("500", "look.nits.500")],
        first: Some("XIAOHU_NATIVE_HDR_PAPER_WHITE"),
    },
    Start {
        key: "hdr_max_nits",
        store: Store::Menu,
        values: &[("auto", "menu.choice.auto"), ("400", "look.nits.400"), ("600", "look.nits.600"), ("800", "look.nits.800"), ("1000", "look.nits.1000"), ("1500", "look.nits.1500"), ("2000", "look.nits.2000"), ("4000", "look.nits.4000")],
        first: Some("XIAOHU_NATIVE_HDR_MAX_NITS"),
    },
    // ReBAR: card memory the CPU writes straight into (`GPU_UPLOAD` heaps or
    // NVAPI CPU-visible memory). On by default (owner 2026-12-16).
    Start { key: "rebar", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_GPU_UPLOAD") },
    // Reverse ReBAR: past a line under the budget, memory goes to the PC's (`crate::panels::f1::base::gpu::rrb`). Off by
    // default; for cards well under 8 GB, holding the card under its budget (owner 2026-12-21).
    Start { key: "rrb", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_RRB") },
    Start {
        key: "skip_intro",
        store: Store::Menu,
        values: &[("0", "menu.choice.off"), ("1", "look.skip_intro.once"), ("all", "look.skip_intro.all")],
        first: Some("XIAOHU_NATIVE_SKIP_BINK"),
    },
    Start {
        key: "dark_title",
        store: Store::Menu,
        values: &[("auto", "menu.choice.auto"), ("1", "menu.choice.on"), ("0", "menu.choice.off")],
        first: Some("XIAOHU_NATIVE_DARK_TITLE"),
    },
    Start { key: "map_drag_invert", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_MAP_DRAG_INVERT") },
    Start {
        key: "dualsense",
        store: Store::Menu,
        values: &[("auto", "menu.choice.auto"), ("1", "menu.choice.on"), ("0", "menu.choice.off")],
        first: Some("XIAOHU_NATIVE_DUALSENSE"),
    },
    // Textures kept on the disk as they are once unpacked (`crate::system`, `store.rs`): nothing by itself, for it is the player's disk.
    Start {
        key: "texture_store",
        store: Store::Menu,
        values: &[("", "menu.choice.off"), ("10", "10 GB"), ("20", "20 GB"), ("40", "40 GB")],
        first: Some("XIAOHU_NATIVE_DSTORAGE_CACHE_GB"),
    },
    Start {
        key: "stream_budget",
        store: Store::Menu,
        values: &[
            ("", "menu.value.default"),
            ("2000", "2000 MB"),
            ("2200", "2200 MB"),
            ("2500", "2500 MB"),
            ("3000", "3000 MB"),
            ("4000", "4000 MB"),
            ("5000", "5000 MB"),
            ("6000", "6000 MB"),
        ],
        first: Some("--stream-budget"),
    },
    Start {
        key: "card_budget",
        store: Store::Menu,
        values: &[
            ("", "menu.value.default"),
            ("4096", "4096 MB"),
            ("6144", "6144 MB"),
            ("8192", "8192 MB"),
            ("10240", "10240 MB"),
            ("12288", "12288 MB"),
            ("16384", "16384 MB"),
            ("20480", "20480 MB"),
        ],
        first: Some("--card-budget"),
    },
    // Xiaohu Native's F1 > Memory rows (CARRY.md row 2 and the Memory tab). Each
    // keeps Xiaohu Native's variable and default; `apps/start` `run::menu_choices`
    // hands a kept value on. Rows in [`NOT_IN_BUILD`] are shown dimmed.
    Start { key: "wc_no_back", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_WC_NO_BACK") },
    Start {
        key: "inplace_view",
        store: Store::Menu,
        values: &[("0", "look.inplace_view.off"), ("1", "look.inplace_view.part"), ("2", "look.inplace_view.buffers")],
        first: Some("XIAOHU_NATIVE_INPLACE_VIEW"),
    },
    Start { key: "soft_views", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_SOFT_VIEWS") },
    Start { key: "texture_no_wait", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_TEXTURE_NO_WAIT") },
    Start {
        key: "texture_pass_budget",
        store: Store::Menu,
        values: &[("auto", "menu.choice.auto"), ("8", "8 ms"), ("16", "16 ms")],
        first: Some("XIAOHU_NATIVE_TEXSPK_PASS_MS"),
    },
    Start {
        key: "host_cache",
        store: Store::Menu,
        values: &[
            ("auto", "menu.choice.auto"),
            ("0", "menu.choice.off"),
            ("256", "256 MB"),
            ("512", "512 MB"),
            ("1024", "1 GB"),
            ("2048", "2 GB"),
            ("3072", "3 GB"),
            ("4096", "4 GB"),
            ("6144", "6 GB"),
            ("8192", "8 GB"),
            ("12288", "12 GB"),
            ("16384", "16 GB"),
        ],
        first: None,
    },
    Start {
        key: "ram_trim",
        store: Store::Menu,
        values: &[
            ("driver-cache", "look.ram_trim.driver_cache"),
            ("soft", "look.ram_trim.soft"),
            ("whole", "look.ram_trim.whole"),
            ("off", "menu.choice.off"),
        ],
        first: Some("XIAOHU_NATIVE_RAM_TRIM"),
    },
    Start { key: "pipeline_release", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_PIPELINE_RELEASE") },
    // One of two chiplets for the game (`crate::system::cores`).
    Start { key: "cores", store: Store::Menu, values: &[("free", "menu.choice.off"), ("ccd", "menu.choice.on")], first: Some("XIAOHU_NATIVE_CORES") },
    Start { key: "audio_heap_lock", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_AUDIO_HEAP_LOCK") },
    // Xiaohu Native's PRECOMPILE WORKERS (Tools): the workers of the next shader preload
    // (`xiaohu-native preload`, `XIAOHU_NATIVE_PRELOAD_JOBS`); auto is each step's own default.
    // Whose controls the keyboard and the mouse have at the next start.
    Start {
        key: "pc_controls",
        store: Store::Menu,
        values: &[("truekeys", "TrueKeys"), ("xiaohu-native", "Xiaohu Native")],
        first: Some("XIAOHU_NATIVE_PC_CONTROLS"),
    },
    Start { key: "preload_workers", store: Store::Menu, values: PRELOAD_WORKERS, first: Some("XIAOHU_NATIVE_PRELOAD_JOBS") },
    // A start fills all the room there is for pipelines (`crate::render`'s `programs.rs`, `complete_at_start`). It rests on a PC with 16 GB or less.
    Start { key: "more_shaders", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_PC_RENDER_AHEAD_COMPLETE") },
    // Xiaohu Native's F1 Lighting rows and its ray tracing rows (`super::lighting`).
    Start { key: "light_estimate", store: Store::Menu, values: super::lighting::LIGHT_ESTIMATE, first: Some("XIAOHU_NATIVE_AMBIENT") },
    Start { key: "shadow_lift", store: Store::Menu, values: super::lighting::SHADOW_LIFT, first: Some("XIAOHU_NATIVE_SHADOW_LIFT") },
    // Live SDR & HDR picture grading in screen.hlsl (off by default: XIAOHU_NATIVE_PICTURE_GRADE=1).
    Start { key: "picture_grade", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_PICTURE_GRADE") },
    Start { key: "picture_contrast", store: Store::Menu, values: GRADE_PCT, first: Some("XIAOHU_NATIVE_CONTRAST") },
    Start { key: "picture_saturation", store: Store::Menu, values: GRADE_PCT, first: Some("XIAOHU_NATIVE_SATURATION") },
    Start { key: "picture_highlights", store: Store::Menu, values: GRADE_PCT, first: Some("XIAOHU_NATIVE_HIGHLIGHTS") },
    Start { key: "picture_shadows", store: Store::Menu, values: GRADE_PCT, first: Some("XIAOHU_NATIVE_SHADOWS") },
    Start { key: "neutral_probe", store: Store::Menu, values: super::lighting::NEUTRAL_PROBE, first: Some("XIAOHU_NATIVE_PROBE_NEUTRAL") },
    Start { key: "reflection_estimate", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_AMBIENT_SPECULAR") },
    Start { key: "fog_cap", store: Store::Menu, values: super::lighting::FOG_CAP, first: Some("XIAOHU_NATIVE_AMBIENT_AIR") },
    Start { key: "water_light", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_WATER_LIGHT") },
    Start { key: "leave_out", store: Store::Menu, values: super::lighting::LEAVE_OUT, first: Some("XIAOHU_NATIVE_LEAVE_OUT") },
    // Finer sun shadow maps, farther cascade reach, every-pixel CSM, low soft-shadow filter, and narrower sun edges (`crate::engine::crisp_shadows`).
    Start { key: "crisp_shadows", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_CRISP_SHADOWS") },
    // Keep moving vehicles in sun-shadow cascades 2 and 3 (`crate::engine::mends::FAR_CAR_SHADOWS`, off by default).
    Start { key: "far_car_shadows", store: Store::Menu, values: OFF_ON, first: Some(crate::engine::mends::FAR_CAR_SHADOWS) },
    // Strands one drawn pixel wide and no close-up blur on NVIDIA with DLSS (`render/hair.rs`, live, on by default).
    Start { key: "fine_hair", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_FINE_HAIR") },
    Start { key: "distant_rt_shadows", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_DISTANT_RT_SHADOWS") },
    Start { key: "repainted_textures", store: Store::Menu, values: super::lighting::REPAINTED, first: None },
    Start { key: "chroma_scrub", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_AMBIENT_CHROMA_SCRUB") },
    Start { key: "mirror_light", store: Store::Menu, values: super::lighting::MIRROR_LIGHT, first: Some("XIAOHU_NATIVE_MIRROR_AMBIENT") },
    Start { key: "ray_tracing", store: Store::Menu, values: super::lighting::RAY_TRACING, first: Some("XIAOHU_NATIVE_MENU_RT") },
    Start { key: "hw_rt_host", store: Store::Menu, values: super::lighting::HW_RT_HOST, first: None },
    Start { key: "hw_rt_positions", store: Store::Menu, values: super::lighting::HW_RT_POSITIONS, first: None },
    Start { key: "hw_rt_compact", store: Store::Menu, values: super::lighting::HW_RT_COMPACT, first: None },
    // Xiaohu Native's F1 > Frame generation and Display and info rows the base had not
    // (`xiaohu-native run` sets their variables: `apps/start/src/display_rows.rs`).
    Start { key: "fsr4_int8", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_FSR4_INT8") },
    Start { key: "movie_gate", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_MOVIE_GATE") },
    // The words over the picture when the view changes (`crate::settings::change_first_person`).
    Start { key: "view_notice", store: Store::Menu, values: SHOWN_HIDDEN, first: None },
    Start { key: "view_key", store: Store::Menu, values: ON_OFF, first: None },
    // The game is silent while another window is in front (`xiaohu_native_sound::quiet_behind`).
    Start { key: "quiet_behind", store: Store::Menu, values: OFF_ON, first: None },
    // The small window while the picture waits for shaders (`crate::panels::building`).
    Start { key: "building_notice", store: Store::Menu, values: SHOWN_HIDDEN, first: None },
    Start { key: "cutscene_gate", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_CUTSCENE_GATE") },
    Start { key: "fg_keep_full", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_FG_KEEP_FULL") },
    Start { key: "fg_room", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_FG_ROOM") },
    Start { key: "fg_few_real_warn", store: Store::Menu, values: OFF_ON, first: None },
    Start { key: "what_limits_fps", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_ADVISOR") },
    Start { key: "fps_line", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_FPS_LINE") },
    // Xiaohu Native's Stats rows: what the panel (F3) shows, at once (`XIAOHU_NATIVE_PANEL_*`).
    Start {
        key: "stats_see",
        store: Store::Menu,
        values: &[("", "look.stats_see.default"), ("25", "25%"), ("50", "50%"), ("75", "75%"), ("100", "100%")],
        first: Some("XIAOHU_NATIVE_PANEL_SEE"),
    },
    Start { key: "stats_fps", store: Store::Menu, values: SHOWN_HIDDEN, first: Some("XIAOHU_NATIVE_PANEL_FPS") },
    Start { key: "stats_game", store: Store::Menu, values: HIDDEN_SHOWN, first: Some("XIAOHU_NATIVE_PANEL_GAME") },
    Start { key: "stats_picture", store: Store::Menu, values: HIDDEN_SHOWN, first: Some("XIAOHU_NATIVE_PANEL_PICTURE") },
    Start { key: "stats_gpu", store: Store::Menu, values: SHOWN_HIDDEN, first: Some("XIAOHU_NATIVE_PANEL_GPU") },
    Start { key: "stats_gpu_temp", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_PANEL_GPU_TEMP") },
    Start { key: "stats_memory", store: Store::Menu, values: SHOWN_HIDDEN, first: Some("XIAOHU_NATIVE_PANEL_MEMORY") },
    Start { key: "stats_cpu", store: Store::Menu, values: SHOWN_HIDDEN, first: Some("XIAOHU_NATIVE_PANEL_CPU") },
    Start { key: "stats_specs", store: Store::Menu, values: HIDDEN_SHOWN, first: Some("XIAOHU_NATIVE_PANEL_SPECS") },
    Start { key: "stats_graphs", store: Store::Menu, values: SHOWN_HIDDEN, first: Some("XIAOHU_NATIVE_PANEL_GRAPHS") },
    Start { key: "stats_cost", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_PANEL_COST") },
    Start { key: "tearing", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_TEARING") },
    Start {
        key: "pace",
        store: Store::Menu,
        values: &[("0", "menu.choice.off"), ("auto", "menu.choice.auto"), ("1", "look.pace.1"), ("2", "look.pace.2"), ("4", "look.pace.4")],
        first: Some("XIAOHU_NATIVE_PACE"),
    },
    Start { key: "keep_awake", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_KEEP_AWAKE") },
    // F1 > Display and info > Power: the render and recording threads held at highest
    // priority (`crate::panels::f1::base::modules::recordside`); off by default (it can starve the sound threads).
    Start { key: "record_side", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_RECORD_SIDE") },
    // F1 > Display and info > Achievements: off, none are kept or shown and the
    // pause menu has no Achievements entry (`crate::panels::f1::base::achievements::enabled`), from the next start.
    Start { key: "achievements", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_ACHIEVEMENTS") },
    Start { key: "pause_entries", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_PAUSE_ENTRIES") },
    // F1 > Display and info > Screenshots: where the screenshot key saves
    // (`crate::panels::f1::base::modules::display`, read at each shot).
    Start {
        key: "screenshot_folder",
        store: Store::Menu,
        values: &[("xiaohu-native", "look.shot_folder.xiaohu_native"), ("pictures", "look.shot_folder.pictures"), ("captures", "look.shot_folder.captures")],
        first: Some("XIAOHU_NATIVE_SCREENSHOT_DIR"),
    },
    // The phone's photos as picture files too, in Pictures (`crate::phone_photos`), from the next start.
    Start { key: "phone_photos", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_PHONE_PHOTOS") },
    // Photo Mode (`crate::scene::photo`), from the next start; its third choice opens it now and is not kept.
    Start { key: "photo_mode", store: Store::Menu, values: PHOTO_MODE, first: Some(crate::scene::photo::SWITCH) },
    Start {
        key: "pause_idle",
        store: Store::Menu,
        values: &[("0", "menu.choice.off"), ("60", "look.pause_idle.60"), ("300", "look.pause_idle.300")],
        first: Some("XIAOHU_NATIVE_PAUSE_IDLE_SECS"),
    },
    // Fewer frames while another window is in front (`crate::render::frames`), and one more key for this menu (`crate::panels`): both at once.
    Start {
        key: "background_fps",
        store: Store::Menu,
        values: &[("0", "menu.choice.off"), ("60", "60 FPS"), ("30", "30 FPS"), ("15", "15 FPS")],
        first: Some("XIAOHU_NATIVE_BACKGROUND_FPS"),
    },
    Start {
        key: "menu_key",
        store: Store::Menu,
        values: &[("0", "menu.choice.off"), ("insert", "Insert"), ("home", "Home"), ("end", "End"), ("f11", "F11")],
        first: Some("XIAOHU_NATIVE_MENU_KEY"),
    },
    Start { key: "skip_start", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_SKIP_START") },
    Start {
        key: "dsp_gain",
        store: Store::Menu,
        values: &[("1", "look.dsp_gain.default"), ("1.5", "1.5"), ("2", "2"), ("3", "3"), ("4", "4")],
        first: Some("XIAOHU_NATIVE_DSP_GAIN"),
    },
    // Xiaohu Native's Controls rows (its F1 menu): MOUSE CAPTURE, DIRECT MOUSE AIM,
    // MAP KEY SPEED (live), ENGLISH KEYBOARD, OTHER CONTROLLERS and STADIA
    // CONTROLLER. `xiaohu-native run` hands each to the next start as its variable.
    Start { key: "mouse_capture", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_MOUSE_CAPTURE") },
    Start { key: "menu_mouse", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_MENU_MOUSE") },
    // Which page F1 opens on (`look::front`): the first one, or the one that was open last.
    Start { key: "menu_opens", store: Store::Menu, values: &[("first", "look.menu_opens.first"), ("last", "look.menu_opens.last")], first: None },
    // F1 as a box in the middle, or a column down the left edge (anth_iv, 12-17).
    Start { key: "menu_layout", store: Store::Menu, values: &[("middle", "look.menu_layout.middle"), ("left", "look.menu_layout.left"), ("right", "look.menu_layout.right")], first: Some("XIAOHU_NATIVE_MENU_LAYOUT") },
    Start { key: "menu_graphs", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_MENU_GRAPHS") },
    Start { key: "bindings_only", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_BINDINGS_ONLY") },
    Start { key: "wheel_hold", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_WHEEL_HOLD") },
    Start { key: "wheel_sensitivity", store: Store::Menu,
        values: &[("0.008", "0.008"), ("0.004", "0.004"), ("0.012", "0.012"), ("0.016", "0.016"), ("0.024", "0.024")],
        first: Some("XIAOHU_NATIVE_WHEEL_SENS") },
    Start { key: "map_drag_sensitivity", store: Store::Menu,
        values: &[("2.5", "2.5"), ("0.5", "0.5"), ("1", "1"), ("5", "5"), ("10", "10")],
        first: Some("XIAOHU_NATIVE_MAP_DRAG_SENS") },
    Start { key: "native_mouse", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_NATIVE_MOUSE") },
    Start { key: "map_key_speed", store: Store::Menu, values: MAP_KEY_SPEEDS, first: Some("XIAOHU_NATIVE_KEY_STICK_MENU") },
    Start { key: "english_keyboard", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_IME_ENGLISH") },
    Start { key: "game_keyboard", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_GAME_KEYBOARD") },
    Start { key: "generic_pads", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_GENERIC_PADS") },
    Start { key: "hid_pads", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_HID_PADS") },
    // Xiaohu Native's Picture rows (`super::picture`).
    Start { key: "picture_preset", store: Store::Menu, values: PICTURE_PRESETS, first: None },
    // For one start (`base::begin::before_settings`): nothing of it is written into the other rows.
    Start { key: "fps60", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_FPS60") },
    // As "60 fps": nothing of it is written into the other rows (`base/extra_fps.rs` has the parts).
    Start { key: "extra_fps", store: Store::Menu, values: EXTRA_FPS, first: Some(super::base::extra_fps::SWITCH) },
    Start { key: "optimised", store: Store::Menu, values: OPTIMISED, first: Some("XIAOHU_NATIVE_OPTIMISED") },
    Start { key: super::base::begin::TIMING, store: Store::Menu, values: REFLEX_TIMING, first: Some(crate::render::reflex::TIMING) },
    // Some of the light beside the draws (`crate::engine::threads_async`), with lists of ours that go on there (`crate::render::hooks`): a beta, for players to try.
    Start { key: "second_queue", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_SECOND_QUEUE") },
    // A draw takes the other form of its pipeline while its own is not there (`crate::render`'s `relative.rs`). Not for a Radeon.
    Start { key: "shorter_waits", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_PC_RENDER_RELATIVES") },
    Start {
        key: "aspect_ratio",
        store: Store::Menu,
        values: &[
            ("16:9", "16:9"),
            ("16:10", "16:10 (2304 × 1440)"),
            ("21:9", "21:9 (3440 × 1440)"),
            ("32:9", "32:9 (5120 × 1440)"),
            ("3:2", "3:2 (2160 × 1440)"),
            ("4:3", "4:3 (1920 × 1440)"),
        ],
        first: Some("XIAOHU_NATIVE_ASPECT"),
    },
    Start {
        key: "ultrawide",
        store: Store::Menu,
        values: &[("auto", "menu.choice.auto"), ("enabled", "look.value.uw_enabled"), ("disabled", "look.value.uw_disabled")],
        first: None,
    },
    Start {
        key: "ultrawide_scale",
        store: Store::Menu,
        values: &[("100", "100%"), ("80", "80%"), ("120", "120%")],
        first: None,
    },
    // Supersampling (`crate::panels::f1::base::core::supersample`): the title's output at the Resolution times the
    // factor, filtered down to the window at the present.
    Start {
        key: "supersampling",
        store: Store::Menu,
        values: &[("0", "menu.choice.off"), ("1.25", "1.25x"), ("1.5", "1.5x"), ("2", "2x")],
        first: Some("XIAOHU_NATIVE_SUPERSAMPLING"),
    },
    Start {
        key: "adapter",
        store: Store::Menu,
        values: &[
            ("", "menu.choice.auto"),
            ("#1", "look.start.adapter.card1"),
            ("#2", "look.start.adapter.card2"),
            ("#3", "look.start.adapter.card3"),
            ("#4", "look.start.adapter.card4"),
        ],
        first: Some("XIAOHU_NATIVE_ADAPTER"),
    },
    // Which screen the window opens on (`crate::system::screens`).
    Start {
        key: "monitor",
        store: Store::Menu,
        values: &[
            ("", "menu.choice.auto"),
            ("#1", "look.start.monitor.one"),
            ("#2", "look.start.monitor.one"),
            ("#3", "look.start.monitor.one"),
            ("#4", "look.start.monitor.one"),
        ],
        first: None,
    },
    Start {
        key: "sharpener",
        store: Store::Menu,
        values: &[("nis", "NIS"), ("cas", "CAS"), ("rcas", "RCAS")],
        first: Some("XIAOHU_NATIVE_SHARPENER"),
    },
    Start { key: "mip_bias", store: Store::Menu, values: MIP_BIASES, first: Some("XIAOHU_NATIVE_MIP_BIAS") },
    Start {
        key: "aniso",
        store: Store::Menu,
        // (The first is what this renderer does by itself.)
        values: &[("16", "16x"), ("8", "8x"), ("4", "4x"), ("2", "2x"), ("0", "menu.choice.off")],
        first: Some("XIAOHU_NATIVE_ANISO"),
    },
    // Xiaohu Native's Screen effects rows (`xiaohu_native_loader::title_patch`, `xiaohu_native_loader::weather`,
    // `xiaohu_native_shader::emit` postfx).
    Start { key: "vignette", store: Store::Menu, values: EFFECT, first: Some("XIAOHU_NATIVE_NO_VIGNETTE") },
    Start { key: "aim_vignette", store: Store::Menu, values: EFFECT, first: Some("XIAOHU_NATIVE_NO_AIM_VIGNETTE") },
    Start {
        key: "darkening_strength",
        store: Store::Menu,
        values: &[("custom", "look.start.darkening_strength.custom"), ("0", "0%"), ("25", "25%"), ("50", "50%"), ("75", "75%"), ("100", "100%")],
        first: Some("XIAOHU_NATIVE_DARKENING_STRENGTH"),
    },
    Start { key: "screen_gradient", store: Store::Menu, values: EFFECT, first: Some("XIAOHU_NATIVE_NO_SCREEN_GRADIENT") },
    Start { key: "screen_overlay", store: Store::Menu, values: EFFECT, first: Some("XIAOHU_NATIVE_NO_SCREEN_OVERLAY") },
    Start { key: "lens_flare", store: Store::Menu, values: EFFECT, first: Some("XIAOHU_NATIVE_NO_LENS_FLARE") },
    // The noise the engine lays over the picture (`crate::engine::effects`, `grain`): there by itself, as the game has it; off
    // (`XIAOHU_NATIVE_NO_FILM_GRAIN=1`, which `base::begin` gives it) leaves it out from the next start.
    Start { key: "film_grain", store: Store::Menu, values: ON_OFF, first: Some(FILM_GRAIN) },
    Start { key: "depth_of_field", store: Store::Menu, values: DEPTH_OF_FIELD, first: Some("XIAOHU_NATIVE_NO_DOF") },
    // Shown by default, unlike the rows above: off (`XIAOHU_NATIVE_NO_HEAT_HAZE=1`) leaves out the
    // shimmer alone, where the Lighting tab's `leave_out` also skips the heap defrag.
    Start { key: "heat_haze", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_NO_HEAT_HAZE") },
    // The pattern in fog and smoke evened out (`crate::render::smooth`): off by default, at once.
    Start { key: "fog_filter", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_FOG_FILTER") },
    // Static per-pixel dither in the present against banding (`crate::render::screen`, `XIAOHU_NATIVE_DEBAND=1`): off by default, from the next start.
    Start { key: "deband", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_DEBAND") },
    // DLSS Ray Reconstruction (`XIAOHU_NATIVE_RR=1`): off by default, at the next start.
    Start { key: "ray_reconstruction", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_RR") },
    // The light around and the reflections in fewer frames (`crate::engine::parts`, `RT_FASTER`): three parts together, for players to try.
    Start { key: "rt_faster", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_RT_FASTER") },
    // Five things that make rays cheaper, together (`crate::render`'s `faster_rays.rs`). NVIDIA's cards alone.
    Start { key: "faster_rays", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_FASTER_RAYS") },
    // Windows that reflect, the sky's light in shade, and none of it under a roof, where ray tracing is off (`crate::engine::parts`, `RAYLESS_LIGHT`): four parts
    // of the light estimate together.
    Start { key: "rayless_light", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_RAYLESS_LIGHT") },
    // For cards whose memory runs full (`crate::render::limit`, `MODE`): two switches together, for players to try.
    Start { key: "eight_gb", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_EIGHT_GB_MODE") },
    // Keep the nearest streamed textures (ground, people, player car) sharper than Texture quality (`crate::engine::small`, live).
    Start { key: "texture_nearest", store: Store::Menu, values: TEXTURE_ZONE, first: Some(crate::engine::TEXTURE_NEAREST_SWITCH) },
    // Keep nearby streamed textures (signs, walls, close cars) sharper than Texture quality (`crate::engine::small`, live).
    Start { key: "texture_near", store: Store::Menu, values: TEXTURE_ZONE, first: Some(crate::engine::TEXTURE_NEAR_SWITCH) },
    // Sharper roads/roadside textures above 100 km/h and smooth near/tree fade-in (`crate::engine::at_speed`, `BUNDLE`).
    Start { key: "sharp_at_speed", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_SHARP_AT_SPEED") },
    // Finer trees, things and people farther out, and softer changes between their models (`crate::engine::far_detail`, `BUNDLE`). It goes off after a bad end,
    // as the second queue does.
    Start { key: "far_detail", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_FAR_DETAIL") },
    // Three things that make drawing the world's objects leaner, together (`crate::render`'s `leaner_objects.rs`). NVIDIA's cards alone.
    Start { key: "leaner_objects", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_LEANER_OBJECTS") },
    // Its model (`XIAOHU_NATIVE_RR_PRESET`): NGX's own pick by default, shown as F (what it picks on a
    // current driver; E on one older than 580), `lighter` (tries Preset A, falling back to D then auto),
    // or the transformer presets D and E.
    Start {
        key: "rr_preset",
        store: Store::Menu,
        values: &[("", "Auto (F)"), ("lighter", "Lighter"), ("d", "D"), ("e", "E")],
        first: Some("XIAOHU_NATIVE_RR_PRESET"),
    },
    // Its raw reflections (`XIAOHU_NATIVE_RR_RAW`): off by default, at the next start.
    Start { key: "rr_raw", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_RR_RAW") },
    // What water mirrors gathered from its rays (`crate::render::smooth`): on by default (skipped under RR), at once.
    Start { key: "water_filter", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_WATER_FILTER") },
    Start {
        key: "weather",
        store: Store::Menu,
        values: &[("game", "look.start.weather.game"), ("rain", "look.start.weather.rain"), ("classic", "look.start.weather.varied")],
        first: Some("XIAOHU_NATIVE_WEATHER"),
    },
    // Xiaohu Native's F1 > Advanced (for tests), in its order; `super::advanced` says
    // which work in this build and which wait for their feature (dimmed).
    Start { key: "early_depth", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_EARLY_DEPTH") },
    Start { key: "relay", store: Store::Menu, values: STAGES, first: Some("XIAOHU_NATIVE_RELAY") },
    Start { key: "card_steps", store: Store::Menu, values: STAGES, first: Some("XIAOHU_NATIVE_CARD_STEPS") },
    Start { key: "placed_fills", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_PLACED_FILLS") },
    Start { key: "narrow_barriers", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_NARROW_BARRIERS") },
    Start { key: "indirect_batch", store: Store::Menu, values: STAGES, first: Some("XIAOHU_NATIVE_INDIRECT_BATCH") },
    // The base's card copies start at 1 MiB: its default stays (Xiaohu Native's launcher sets 64).
    Start { key: "card_buffers_min_kb", store: Store::Menu, values: &[("1024", "1024"), ("64", "64")], first: Some("XIAOHU_NATIVE_CARD_BUFFERS_MIN_KB") },
    Start {
        key: "port_constants",
        store: Store::Menu,
        values: &[("", "menu.choice.auto"), ("0", "menu.choice.off"), ("1", "menu.choice.on")],
        first: Some("XIAOHU_NATIVE_PORT_CONSTANTS"),
    },
    Start { key: "thin", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_THIN") },
    Start { key: "join_parts", store: Store::Menu, values: &[("8", "8"), ("1", "look.advanced.join_parts_off")], first: Some("XIAOHU_NATIVE_JOIN_PARTS") },
    Start { key: "async_submit", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_ASYNC_SUBMIT") },
    // The base's added recording threads: by default half of the processor's, 6 to 8.
    Start {
        key: "recording_threads",
        store: Store::Menu,
        values: &[("", "menu.choice.auto"), ("title", "look.advanced.threads_title"), ("6", "6"), ("7", "7"), ("8", "8")],
        first: Some("XIAOHU_NATIVE_RECORDING_THREADS"),
    },
    // Two of them record the lighting (`crate::engine::light_halves`, which says whether it is on by itself): a beta. It goes off after a bad end, as the second
    // queue does.
    Start { key: "light_halves", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_PC_LIGHT_HALVES") },
    Start { key: "bake_flush_narrow", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_BAKE_FLUSH_NARROW") },
    Start { key: "rain_range", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_RAIN_RANGE") },
    Start { key: "record_guard", store: Store::Menu, values: ON_OFF, first: Some("XIAOHU_NATIVE_RECORD_GUARD") },
    Start { key: "skip_title_asserts", store: Store::Menu, values: OFF_ON, first: Some("XIAOHU_NATIVE_SKIP_TITLE_ASSERTS") },
];

/// Xiaohu Native's rows whose feature this build does not have yet: shown dimmed,
/// not changed, with the note (a message key) that says why. PARITY.md
/// lists them.
pub(super) const NOT_IN_BUILD: &[(&str, &str)] = &[
    ("inplace_view", "look.start.inplace_view.missing"),
    ("soft_views", "look.start.soft_views.missing"),
    ("texture_pass_budget", "look.start.texture_pass_budget.missing"),
];

/// The note of a row [`NOT_IN_BUILD`] holds.
pub(super) fn not_in_build(key: &str) -> Option<&'static str> {
    NOT_IN_BUILD.iter().find(|(k, _)| *k == key).map(|(_, note)| *note)
}

pub(super) fn start(key: &str) -> Option<usize> {
    STARTS.iter().position(|s| s.key == key)
}

/// A value's name as shown.
pub(super) fn name(text: &'static str) -> &'static str {
    crate::panels::f1::base::core::i18n::lookup(text).unwrap_or(text)
}

/// A row of the menu's own file as `xiaohu-native run`'s tests see it.
pub struct StartRow {
    pub key: &'static str,
    /// The values the menu can keep: every one but the row's default.
    pub kept: Vec<&'static str>,
    pub default: &'static str,
}

/// The rows of the menu's own file that set a variable at the start and can be changed in
/// this build: `xiaohu-native run` must hand on every value of `kept`, or the row shows a choice
/// the run does not make (its tests go through them).
pub fn start_rows() -> Vec<StartRow> {
    STARTS
        .iter()
        .enumerate()
        .filter(|(i, o)| {
            o.store == Store::Menu
                && o.first.is_some()
                && !super::advanced::waiting(*i)
                && not_in_build(o.key).is_none()
                && !super::lighting::locked(o.key)
        })
        .map(|(_, o)| {
            let default = o.values[default_of(o)].0;
            StartRow { key: o.key, kept: o.values.iter().map(|(v, _)| *v).filter(|v| *v != default).collect(), default }
        })
        .collect()
}

/// The index of a start option's value as kept (0, the default, when not kept).
pub(super) fn current(s: &State, i: usize) -> usize {
    let o = &STARTS[i];
    if o.key == "panel_shown" {
        // (What shows now: F9 changes it too.)
        return crate::panels::f1::base::gpu::overlay::perf::size() as usize;
    }
    if let Some(now) = ours::now(o.key, o.values) {
        return now;
    }
    if let Some(now) = super::base::at_once::now(o.key) {
        // (A key changes one of them too.)
        return o.values.iter().position(|(v, _)| *v == now).unwrap_or(0);
    }
    if o.key == "achievements" && menu::value(s, o.key).is_none() {
        return usize::from(crate::achievements::wanted_outside());
    }
    if o.key == "ray_tracing" && menu::value(s, o.key).is_none() {
        // Kept nothing: the card's default is what runs (off on AMD RX 6000 and on
        // 8 GB cards), so the row shows that and not "hardware".
        let run = if crate::panels::f1::base::gpu::ray_tracing_off() { "off" } else { "hardware" };
        return o.values.iter().position(|(v, _)| *v == run).unwrap_or(0);
    }
    let kept = match o.store {
        Store::Menu => menu::value(s, o.key),
        Store::Controls => match o.key {
            "sensitivity" => {
                let current = mouse::look_sensitivity();
                return o.values.iter().enumerate().min_by(|(_, a), (_, b)| {
                    let distance = |v: &str| (current - v.parse::<f32>().unwrap_or(1.0)).abs();
                    distance(a.0).total_cmp(&distance(b.0))
                }).map_or(0, |(idx, _)| idx);
            }
            "invert_y" => return usize::from(mouse::look_invert_y()),
            "lt_strength" | "rt_strength" | "strength_step" => return nearest(o, strength_now(o.key)),
            "gas_rise" => return nearest(o, f32::from(mouse::gas_rise())),
            "fly_keys" => Some(mouse::fly_keys().to_owned()),
            key if key.starts_with("vibration_") || key == "trigger_vibration_strength" => {
                return vibration_now(o, key);
            }
            key if xiaohu_native_input::sticks::is(key) => {
                let _ = mouse::look_sensitivity(); // reads controls.ini the first time
                let now = xiaohu_native_input::sticks::now(key).unwrap_or_default();
                return o.values.iter().position(|(v, _)| *v == now).unwrap_or_else(|| nearest(o, now.parse().unwrap_or(0.0)));
            }
            "wheel_invert" => return usize::from(mouse::wheel_invert()),
            "mouse_linear_look" => return usize::from(!mouse::linear_look()),
            "lmb_melee" => Some(mouse::lmb_melee().ini_value().to_owned()),
            "vehicle_auto_center" => Some(mouse::auto_center_text(mouse::vehicle_auto_center_mode()).to_owned()),
            _ => None,
        },
    };
    kept.and_then(|k| o.values.iter().position(|(v, _)| *v == k)).unwrap_or_else(|| default_of(o))
}

/// What a KEY PRESS STRENGTH row has now (percent).
fn strength_now(key: &str) -> f32 {
    use crate::panels::f1::base::modules::gameinput::strength;
    let _ = mouse::look_sensitivity(); // reads controls.ini the first time
    match key {
        "lt_strength" => strength::lt(),
        "rt_strength" => strength::rt(),
        _ => strength::step(),
    }
}

/// The value a VIBRATION row has now.
fn vibration_now(o: &Start, key: &str) -> usize {
    use crate::panels::f1::base::modules::gameinput::vibration;
    let _ = mouse::look_sensitivity(); // reads controls.ini the first time
    match vibration::source_of(key) {
        Some(source) => usize::from(!vibration::on(source)),
        None if key == vibration::TRIGGER_KEY => nearest(o, vibration::trigger_strength()),
        None => nearest(o, vibration::strength()),
    }
}

/// The value of `o` nearest to `now` (a number).
fn nearest(o: &Start, now: f32) -> usize {
    o.values
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| {
            let distance = |v: &str| (now - v.parse::<f32>().unwrap_or(f32::MAX)).abs();
            distance(a.0).total_cmp(&distance(b.0))
        })
        .map_or(0, |(i, _)| i)
}

/// The value an option has when the file has none: the first, but for the panels' size, whose
/// default (100 %) is in the middle so that smaller sizes come before it, and for the second
/// queue and the betas of `base::begin::BY_THEMSELVES` on a PC that has them by themselves.
fn default_of(o: &Start) -> usize {
    let usual = match o.key {
        "panel_scale" => "100",
        "second_queue" if crate::engine::threads_async::by_itself() => "1",
        "aniso" => super::base::begin::aniso_by_itself().unwrap_or("16"),
        key if super::base::begin::by_itself(key) => super::base::begin::value_by_itself(key),
        _ => return 0,
    };
    o.values.iter().position(|(v, _)| *v == usual).unwrap_or(0)
}

/// Whether what goes first (the environment, the command line) fixes the option.
pub(super) fn fixed(i: usize) -> bool {
    if ours::is(STARTS[i].key) {
        return ours::fixed(STARTS[i].key);
    }
    if STARTS[i].store == Store::Controls {
        // These environment values supply defaults. The controls file wins.
        return false;
    }
    match super::base::at_once::variable(STARTS[i].key).or(STARTS[i].first) {
        Some(first) if first.starts_with("--") => std::env::args().any(|a| a == first || a.starts_with(&format!("{first}="))),
        // Set by the user, or because of the Controls choice (a DualSense picked
        // fixes its pads and prompts), not from the menu's own row.
        Some(var) => std::env::var_os(var).is_some_and(|v| !v.is_empty()) && (!by_menu(var) || follows_var(var) || super::base::begin::of_sixty(var)),
        None => false,
    }
}

/// The index of the value row `i` shows: while its variable fixes it
/// ([`fixed`]), the variable's value when the row offers it, so that a
/// launcher's `XIAOHU_NATIVE_RR=1` reads On whatever the menu's file keeps (it
/// read Off, the file's value, dimmed); else the kept value
/// (`super::picture::current`).
pub(super) fn shown(s: &State, i: usize) -> usize {
    let kept = super::picture::current(s, i);
    let o = &STARTS[i];
    let var = o.first.filter(|first| !first.starts_with("--") && !ours::is(o.key));
    let value = var.filter(|_| fixed(i)).and_then(|var| std::env::var(var).ok());
    shown_of(o, value.as_deref(), kept)
}

/// [`shown`] of the variable's `value` (`None` when the row is not fixed by
/// one) and the row's `kept` value: the value is first read the way the
/// feature reads it ([`token_of`]); one that means no choice the row offers
/// leaves the kept one.
pub(super) fn shown_of(o: &Start, value: Option<&str>, kept: usize) -> usize {
    value
        .and_then(|value| token_of(o, value))
        .and_then(|token| o.values.iter().position(|(v, _)| *v == token))
        .unwrap_or(kept)
}

/// The row token a launcher's `value` for the row's variable means.
///
/// Why not compare the text: several variables are read in ways the row's
/// tokens do not spell. The screen effect switches are `XIAOHU_NATIVE_NO_...`, so
/// `1` leaves the effect out (the row's Off) and the readers (`xiaohu_native_shader`
/// postfx, `xiaohu-native` picture) take nothing else as `1`, not even ` 1 `. The
/// others go through their own readers, so a spelling the run takes shows
/// the choice the run makes. `None` when it means no row the menu offers.
fn token_of(o: &Start, value: &str) -> Option<String> {
    const NO_SWITCHES: &[&str] = &[
        "XIAOHU_NATIVE_NO_VIGNETTE",
        "XIAOHU_NATIVE_NO_AIM_VIGNETTE",
        "XIAOHU_NATIVE_NO_SCREEN_GRADIENT",
        "XIAOHU_NATIVE_NO_SCREEN_OVERLAY",
        "XIAOHU_NATIVE_NO_LENS_FLARE",
        "XIAOHU_NATIVE_NO_DOF",
        "XIAOHU_NATIVE_NO_HEAT_HAZE",
        FILM_GRAIN,
    ];
    let var = o.first?;
    if NO_SWITCHES.contains(&var) {
        return Some(if value == "1" { "0" } else { "1" }.to_owned());
    }
    let v = value.trim();
    match var {
        "XIAOHU_NATIVE_DLSS_PRESET" => Some(crate::panels::f1::base::gpu::dlss::preset_label(v).to_ascii_lowercase()),
        // NGX's default (0) is the row's Auto; an unknown preset also asks the default.
        "XIAOHU_NATIVE_RR_PRESET" => match crate::panels::f1::base::gpu::dlss::rr_preset_of(Some(v)).unwrap_or(0) {
            0 => Some(String::new()),
            crate::render::rr::LIGHTER => Some("lighter".to_owned()),
            4 => Some("d".to_owned()),
            5 => Some("e".to_owned()),
            _ => None,
        },
        // The variable's words (`crate::panels::f1::base::gpu::slfg`) as the row's.
        "XIAOHU_NATIVE_FG_BACKEND" => match v.to_ascii_lowercase().as_str() {
            "ngx" | "xiaohu-native" => Some("xiaohu-native".to_owned()),
            "streamline" | "sl" => Some("streamline".to_owned()),
            // (Any other word leaves it to the program, as `render::streamline` reads it.)
            _ => Some("auto".to_owned()),
        },
        super::base::extra_fps::SWITCH => Some(super::base::extra_fps::token(v).to_owned()),
        crate::engine::TEXTURE_NEAREST_SWITCH | crate::engine::TEXTURE_NEAR_SWITCH => Some(match crate::engine::parse_texture_zone(v) {
            Some(0) => "0".to_owned(),
            Some(1) => "1".to_owned(),
            Some(2) => "2".to_owned(),
            _ => String::new(),
        }),
        "XIAOHU_NATIVE_DEBAND" | crate::engine::mends::FAR_CAR_SHADOWS | "XIAOHU_NATIVE_FG_KEEP_FULL" | "XIAOHU_NATIVE_FG_ROOM" | "XIAOHU_NATIVE_FPS60" | "XIAOHU_NATIVE_OPTIMISED" | crate::render::reflex::TIMING => match v.to_ascii_lowercase().as_str() {
            "2" if o.key == "optimised" => Some("2".to_owned()),
            // (Both sets together, which only "60 fps" says: the row shows the one that lowers more.)
            "3" if o.key == "optimised" => Some("1".to_owned()),
            "1" | "on" | "true" | "yes" => Some("1".to_owned()),
            _ => Some("0".to_owned()),
        },
        // (As `switch::on` reads them: an Off in another word must not show as the On that these may have by themselves.)
        "XIAOHU_NATIVE_PC_RENDER_AHEAD_COMPLETE" | "XIAOHU_NATIVE_FASTER_RAYS" | "XIAOHU_NATIVE_PC_RENDER_RELATIVES" | "XIAOHU_NATIVE_FINE_HAIR" => match v.to_ascii_lowercase().as_str() {
            "" | "0" | "off" | "false" | "no" => Some("0".to_owned()),
            _ => Some("1".to_owned()),
        },
        // (`2` and `3` are other cuts, and it knows no words: `crate::engine::light_halves`.)
        "XIAOHU_NATIVE_PC_LIGHT_HALVES" => Some(if matches!(v, "1" | "2" | "3") { "1" } else { "0" }.to_owned()),
        "XIAOHU_NATIVE_ADAPTER" => adapter_token(crate::panels::f1::base::gpu::adapter::cards(), v, crate::panels::f1::base::gpu::adapter::active_name()),
        "XIAOHU_NATIVE_SUPERSAMPLING" => {
            if crate::panels::f1::base::core::supersample::is_off(v) {
                return Some("0".to_owned());
            }
            let f = crate::panels::f1::base::core::supersample::factor_of(v)?;
            o.values.iter().find(|(t, _)| t.parse::<f32>().ok() == Some(f)).map(|(t, _)| (*t).to_owned())
        }
        _ => Some(v.to_owned()),
    }
}

/// The host orders matching cards by GPU preference and may fall back on device
/// creation failure, while F1 numbers cards in enumeration order.
fn adapter_token(cards: &[String], requested: &str, active: Option<&str>) -> Option<String> {
    let card = match active {
        Some(active) => cards.iter().position(|name| name.eq_ignore_ascii_case(active.trim())),
        None => cards.iter().position(|name| crate::panels::f1::base::gpu::adapter::matches(name, requested)),
    };
    card.map(|n| format!("#{}", n + 1))
}

/// Whether a start option's variable, of the value `value`, chooses for it:
/// set and not blank (cmd keeps the space of `set XIAOHU_NATIVE_CONTROLS= && ...`).
pub fn env_chooses(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|v| !v.to_string_lossy().trim().is_empty())
}

/// The variables `xiaohu-native run` set from the menu's file (not fixed by the user).
static SET_BY_MENU: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

/// Notes that `var` was set from the menu's file at the start.
pub fn set_by_menu(var: &'static str) {
    SET_BY_MENU.lock().unwrap_or_else(|e| e.into_inner()).push(var);
}

/// The variables `xiaohu-native run` set because of the Controls choice (a DualSense picked:
/// PlayStation prompts), not by the user.
static SET_BY_CONTROLLER: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

/// Notes that `var` follows the Controls choice.
pub fn set_by_controller(var: &'static str) {
    SET_BY_CONTROLLER.lock().unwrap_or_else(|e| e.into_inner()).push(var);
}

/// All variables that come from the menu's rows, not from the player.
pub(crate) fn set_by_rows() -> Vec<&'static str> {
    let of = |all: &Mutex<Vec<&'static str>>| all.lock().unwrap_or_else(|e| e.into_inner()).clone();
    [of(&SET_BY_MENU), of(&SET_BY_CONTROLLER)].concat()
}

/// Whether `var` was set from the menu (its file at the start, or a row since),
/// not by the user.
pub fn by_menu(var: &str) -> bool {
    SET_BY_MENU.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|v| *v == var)
}

/// Rows whose feature reads its variable again when F1 sets it
/// (`crate::panels::f1::base::core::live`): they change at once ([`set_live_row`]).
pub(super) const LIVE_ROWS: &[&str] = &[
    "menu_opens",
    "menu_layout",
    "menu_graphs",
    "mouse_capture",
    "menu_mouse",
    "bindings_only",
    "wheel_hold",
    "wheel_sensitivity",
    "map_drag_invert",
    "map_drag_sensitivity",
    "native_mouse",
    "english_keyboard",
    "game_keyboard",
    // Display and info, audio, Memory: read per frame, per present or per poll.
    "stretch",
    "pause_bars",
    "cutscene_bars",
    "cutscene_gate",
    "fg_keep_full",
    "fg_room",
    "fg_few_real_warn",
    "view_notice",
    "view_key",
    "quiet_behind",
    "building_notice",
    "pace",
    "screenshot_folder",
    "pause_idle",
    "background_fps",
    "menu_key",
    "skip_start",
    "keep_awake",
    "dark_title",
    "dsp_gain",
];

/// Whether row `key` changes at once (see [`LIVE_ROWS`]); the trigger row only
/// once its hooks are in.
pub(super) fn live_row(key: &str) -> bool {
    if super::base::at_once::is(key) {
        return !super::base::at_once::of_the_mouse(key);
    }
    LIVE_ROWS.contains(&key)
}

/// Whether a change of row `key` counts from the next start on: a click on it does nothing to this run. (Who switched "60 fps" off and on in play saw no
/// difference, and nothing said that it waits.)
pub(super) fn from_next_start(key: &str) -> bool {
    // (One that cannot be changed says so itself.)
    if super::lighting::locked(key) {
        return false;
    }
    // (A setting of this program knows when it counts.)
    if let Some(waits) = ours::waits(key) {
        return waits;
    }
    let at_once = super::picture::live(key)
        || super::lighting::live(key)
        || live_row(key)
        || xiaohu_native_input::dualsense::is(key)
        || xiaohu_native_input::sticks::is(key)
        || matches!(
            key,
            "display_mode" | "fps_line" | "what_limits_fps" | "map_key_speed" | "perf_overlay" | "lt_strength" | "rt_strength" | "strength_step" | "sensitivity"
                | "invert_y" | "vehicle_auto_center" | "gas_rise" | "fly_keys" | "wheel_invert" | "lmb_melee" | "mouse_linear_look" | "trigger_vibration_strength"
        )
        || ["panel_", "stats_", "vibration_"].iter().any(|of| key.starts_with(of))
        || (key == "ds_haptics" && crate::panels::f1::base::modules::gameinput::dualsense_haptics_live());
    !at_once
}

/// What each row that counts from the next start on was before the first change in this run.
static BEGAN: OnceLock<Vec<Option<usize>>> = OnceLock::new();

/// Before a change: what this run began with. (The menu's file is read once for all rows, and not for each.)
fn began(s: &mut State) {
    if BEGAN.get().is_none() {
        menu::read_values(s);
        let all = (0..STARTS.len()).map(|i| from_next_start(STARTS[i].key).then(|| current(s, i))).collect();
        let _ = BEGAN.set(all);
    }
}

/// The value this run has of row `i`, where that was changed since and counts from the next start on.
pub(super) fn this_run(s: &State, i: usize) -> Option<usize> {
    // (A row "60 fps" held when the run began and the player has taken since: this run goes on with what "60 fps" gave it.)
    let was = super::base::sixty_own::ran_as(STARTS[i].key).or_else(|| BEGAN.get()?.get(i).copied().flatten())?;
    (was != current(s, i) && !fixed(i) && from_next_start(STARTS[i].key)).then_some(was)
}

/// Whether row `i` was changed in this run and counts from the next start on.
pub(super) fn waits(s: &State, i: usize) -> bool {
    this_run(s, i).is_some()
}

/// The variable's value for row `o` at its value `to`, as `xiaohu-native run` sets it
/// at the start: none for the row's default (the feature's own default).
fn live_value(o: &Start, to: usize) -> Option<&'static str> {
    let value = o.values[to].0;
    (to != default_of(o) && !value.is_empty()).then_some(value)
}

/// Sets `var` from the menu at once (`crate::panels::f1::base::core::live`).
fn set_live_var(var: &'static str, value: Option<&str>) {
    crate::panels::f1::base::core::live::set(var, value);
    if !by_menu(var) {
        set_by_menu(var);
    }
}

/// Row `o` (one of [`LIVE_ROWS`], not fixed by the user's variable) set to its
/// value `to`: its variable at once, and what follows it.
fn set_live_row(s: &State, o: &Start, to: usize) {
    let Some(var) = o.first else { return };
    set_live_var(var, live_value(o, to));
    match o.key {
        "controls" => {
            // A DualSense picked shows PlayStation prompts and reads the
            // PlayStation pads; another choice gives both rows back to the
            // menu. Variables the user set stay as they are.
            let dualsense = o.values[to].0 == "dualsense";
            for (row, forced) in [("dualsense", "1"), ("prompts", "playstation")] {
                let Some(r) = start(row) else { continue };
                let var = STARTS[r].first.unwrap_or_default();
                let user_set = std::env::var_os(var).is_some() && !by_menu(var) && !follows_var(var);
                if user_set {
                    continue;
                }
                if dualsense {
                    crate::panels::f1::base::core::live::set(var, Some(forced));
                    if !follows_var(var) {
                        set_by_controller(var);
                    }
                } else {
                    SET_BY_CONTROLLER.lock().unwrap_or_else(|e| e.into_inner()).retain(|v| *v != var);
                    set_live_var(var, live_value(&STARTS[r], current(s, r)));
                }
            }
            crate::panels::f1::base::modules::gameinput::mouse::controls_changed();
            crate::panels::f1::base::modules::gameinput::dualsense_settings_changed();
        }
        "dualsense" | "ds_triggers" => {
            crate::panels::f1::base::modules::gameinput::dualsense_settings_changed();
        }
        "english_keyboard" => crate::panels::f1::base::modules::ime::changed(),
        "keep_awake" => crate::panels::f1::base::awake::set_live(),
        #[cfg(windows)]
        "dark_title" => crate::panels::f1::base::modules::theme::reapply(),
        _ => {}
    }
}

/// Whether `var` was set because of the Controls choice.
fn follows_var(var: &str) -> bool {
    SET_BY_CONTROLLER.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|v| *v == var)
}

/// Whether row `i` is fixed because of the Controls choice ([`set_by_controller`]).
pub(super) fn follows_controller(i: usize) -> bool {
    STARTS[i].first.is_some_and(|v| SET_BY_CONTROLLER.lock().unwrap_or_else(|e| e.into_inner()).contains(&v))
}

/// [`set`] by the player's own hand on the row: what does nothing without another option takes that one with it.
pub(super) fn pick(s: &mut State, i: usize, to: usize) {
    set(s, i, to);
    let turns_on = |i: usize, to: usize| STARTS[i].values[to].0 == "1";
    if STARTS[i].key == "rr_raw"
        && turns_on(i, to)
        && let Some(rr) = start("ray_reconstruction")
        && !fixed(rr)
        && !super::lighting::locked("ray_reconstruction")
        && !turns_on(rr, current(s, rr))
        && let Some(on) = STARTS[rr].values.iter().position(|v| v.0 == "1")
    {
        set(s, rr, on);
    }
}

/// A row that is a setting of this program goes back to what that is by itself. Its first value need not be that: the window covers the screen, the screen's
/// effects are on, RCAS sharpens, and rays go by the card. The betas that are on by themselves on some PCs, and "More fps with ray tracing", which "Faster ray
/// tracing on NVIDIA" brings along, have no line in the menu's own file then: an Off there is the player's word against them. False: that file keeps the row,
/// whose first value it is.
pub(super) fn clear(s: &mut State, i: usize) -> bool {
    let _ = began(s);
    let key = STARTS[i].key;
    let by_card = key == "aniso" && super::base::begin::aniso_by_itself().is_some();
    if (key == "rt_faster" || by_card || super::base::begin::BY_THEMSELVES.contains(&key)) && super::of_classic(key).is_none() {
        if menu::kept(&s.menu, &s.path, key) {
            menu::set_value(s, key, None);
            tracing::info!("settings       menu: {key} at the next start -> as it is by itself");
        }
        return true;
    }
    let Some(went) = ours::clear(key) else { return false };
    if let Err(why) = went {
        tracing::warn!("menu: {key}: {why}");
        s.menu.note = Some(why);
    }
    true
}

/// A start option set to its value `to` and kept.
pub(super) fn set(s: &mut State, i: usize, to: usize) {
    // (Before the first change: what this run began with.)
    began(s);
    let o = &STARTS[i];
    let value = o.values[to].0;
    if o.key == "panel_shown" {
        // At once and not kept: the panel at the start is `perf_overlay`'s.
        crate::panels::f1::base::gpu::overlay::perf::set_size(crate::panels::f1::base::gpu::overlay::perf::Size::of(to as u32));
        tracing::info!("settings       menu: panel_shown -> {}", name(o.values[to].1));
        return;
    }
    if o.key == "photo_mode" && value == PHOTO_OPEN {
        // At once and not kept: it opens when the menu is closed, or says why not. The row stays as it was.
        crate::scene::photo::asked(true);
        tracing::info!("settings       menu: photo_mode -> open now");
        return;
    }
    if let Some(went) = ours::set(o.key, value) {
        if let Err(why) = went {
            tracing::warn!("menu: {}: {why}", o.key);
            s.menu.note = Some(name(why.leak()).to_owned());
        }
        return;
    }
    // (An Off that was there before says nothing against it: every row that is put back leaves one, and an import does. Who does not want that part chooses
    // Off behind this.)
    if o.key == "faster_rays" && value == "1" && menu::values(s).get("rt_faster").is_some_and(|kept| kept == "0") {
        menu::set_value(s, "rt_faster", None);
    }
    match o.store {
        // Ray tracing keeps every pick, its first one too: where it keeps none the card's
        // default runs, which is off on AMD RX 6000 and on 8 GB cards, so "hardware"
        // picked there was lost at the next start. So does a row the player has in Classic:
        // with nothing kept here Classic's value would be back. And so does the second queue: Off
        // is something else than that nobody chose, for then it may be on by itself. And so does "More fps
        // with ray tracing": who chose Off there does not get it by "Faster ray tracing on NVIDIA".
        // And so do the betas that are on by themselves on some PCs, their On as well: it is the
        // player's word, should a later version have them off again.
        Store::Menu => menu::set_value(
            s,
            o.key,
            ((to != default_of(o)
                || matches!(o.key, "ray_tracing" | "second_queue" | "rt_faster")
                || super::base::begin::BY_THEMSELVES.contains(&o.key)
                || super::of_classic(o.key).is_some())
                && !value.is_empty())
            .then_some(value),
        ),
        Store::Controls => {
            let saved = match o.key {
                "sensitivity" => mouse::set_sensitivity(value.parse().unwrap_or(1.0)),
                "invert_y" => mouse::set_invert_y(value == "1"),
                "wheel_invert" => mouse::set_wheel_invert(value == "1"),
                "mouse_linear_look" => mouse::set_linear_look(value == "1"),
                "lt_strength" | "rt_strength" | "strength_step" => mouse::set_strength_option(o.key, value.parse().unwrap_or(100.0)),
                key if key.starts_with("vibration_") || key == "trigger_vibration_strength" => {
                    mouse::set_vibration_option(key, value)
                }
                key if xiaohu_native_input::sticks::is(key) => mouse::set_stick_option(key, value),
                "lmb_melee" => mouse::set_lmb_melee(mouse::LmbMelee::parse(value).unwrap_or_default()),
                "gas_rise" => mouse::set_gas_rise(value.parse().unwrap_or(0)),
                "fly_keys" => mouse::set_fly_keys(value),
                "vehicle_auto_center" => mouse::set_vehicle_auto_center_mode(
                    mouse::AutoCenterMode::parse(value).unwrap_or(mouse::AutoCenterMode::On)),
                _ => return,
            };
            if let Err(e) = saved {
                tracing::info!("settings       menu: controls.ini not written ({e})");
            }
            return;
        }
    }
    if super::base::at_once::set(o.key, value) {
        tracing::info!("settings       menu: {} -> {}", o.key, name(o.values[to].1));
        return;
    }
    if super::lighting::set_live(o.key, value) {
        tracing::info!("settings       menu: {} -> {}", o.key, name(o.values[to].1));
        return;
    }
    if o.key.starts_with("panel_") {
        // At once: the panels read it at their next painting.
        crate::panels::f1::base::gpu::overlay::panels::set(o.key, value);
        tracing::info!("settings       menu: {} -> {}", o.key, name(o.values[to].1));
        return;
    }
    if let Some(var) = o.key.strip_prefix("stats_").and_then(|_| o.first) {
        // At once, as in Xiaohu Native: the panel reads its `XIAOHU_NATIVE_PANEL_*` switches
        // each time it is drawn.
        // SAFETY: the panel reads them through `std::env`, which holds the same
        // lock as this write; nothing outside Rust reads these variables.
        unsafe {
            if value.is_empty() {
                std::env::remove_var(var);
            } else {
                std::env::set_var(var, value);
            }
        }
        set_by_menu(var);
        tracing::info!("settings       menu: {} -> {}", o.key, name(o.values[to].1));
        return;
    }
    if o.key == "fps_line" || o.key == "what_limits_fps" {
        // At once, as in Xiaohu Native (F2 toggles the advisor too).
        let on = value == "1";
        if o.key == "fps_line" {
            crate::panels::f1::base::gpu::overlay::display::set_fps_line(on);
        } else {
            crate::panels::f1::base::gpu::overlay::display::set_advisor(on);
        }
        tracing::info!("settings       menu: {} -> {}", o.key, name(o.values[to].1));
        return;
    }
    if o.key == "display_mode" {
        // Also at once, as Alt+Enter does.
        let now = crate::panels::f1::base::gpu::set_borderless(value == "borderless");
        tracing::info!("settings       menu: display_mode -> {}{}", name(o.values[to].1), if now { "" } else { " at the next start" });
        return;
    }
    if o.key == "perf_overlay" {
        // At once, as PANEL SHOWN and F9 do, and kept for the next start.
        crate::panels::f1::base::gpu::overlay::perf::set_size(crate::panels::f1::base::gpu::overlay::perf::Size::of(to as u32));
        tracing::info!("settings       menu: perf_overlay -> {}", name(o.values[to].1));
        return;
    }
    if o.key == "cutscene_bars" {
        // (The part keeps nothing but what is drawn now; the menu's file is read at the start.)
        crate::engine::cutscene_bars::show(value == "1");
        return;
    }
    if o.key == "building_notice" {
        crate::panels::building::tell(value == "1");
        return;
    }
    if o.key == "view_notice" {
        crate::settings::say_the_view(value == "1");
        return;
    }
    if o.key == "view_key" {
        crate::settings::let_f7(value == "1");
        return;
    }
    if o.key == "quiet_behind" {
        super::look::quiet_behind(value == "1");
        return;
    }
    if o.key == "cutscene_gate" {
        crate::render::generate::rest_in_cutscenes(value == "1");
        return;
    }
    if o.key == "fg_keep_full" {
        crate::render::generate::keep_when_full(value == "1");
        return;
    }
    if o.key == "fg_room" {
        crate::render::generate::keep_room(value == "1");
        return;
    }
    if o.key == "fg_few_real_warn" {
        crate::render::frames::set_few_real_warn(value == "1");
        return;
    }
    if o.key == "fg_backend" && value == "streamline" {
        crate::render::streamline::picked();
    }
    if live_row(o.key) {
        set_live_row(s, o, to);
        tracing::info!("settings       menu: {} -> {}", o.key, name(o.values[to].1));
        return;
    }
    if o.key == "ds_haptics" {
        let now = crate::panels::f1::base::modules::gameinput::set_dualsense_haptics(value);
        tracing::info!(
            "settings       menu: ds_haptics -> {}{}",
            name(o.values[to].1),
            if now { "" } else { " at the next start" }
        );
        return;
    }
    if o.key == "map_key_speed" {
        // At once, as in Xiaohu Native.
        crate::panels::f1::base::modules::gameinput::set_key_stick_menu(value);
        tracing::info!("settings       menu: map_key_speed -> {}", name(o.values[to].1));
        return;
    }
    tracing::info!("settings       menu: {} at the next start -> {}", o.key, name(o.values[to].1));
}

// ---------------------------------------------------------------- restart

/// Starts xiaohu-native again with the same command line and ends this run. The
/// variables `xiaohu-native run` set from the menu's file are left out, so the new
/// run reads that file again. False if the new run could not be started.
pub(super) fn restart() -> bool {
    restart_then(None)
}

/// F1's PRELOAD SHADERS (Xiaohu Native's Tools action): keeps the list of the
/// title's pipelines, ends this run and starts xiaohu-native again with
/// [`crate::render::ANEW`] for that start alone, which looks for every shader
/// before the title. False if
/// the new run could not be started.
pub fn restart_to_preload() -> bool {
    restart_then(Some("look"))
}

/// F1's CLEAR SHADER CACHE (Xiaohu Native's Tools action): ends this run and starts
/// xiaohu-native again with [`crate::render::ANEW`] for that start alone, which
/// deletes the pipelines made so far before the title. False if the new run could not be started.
pub fn restart_to_clear_shaders() -> bool {
    restart_then(Some("clear"))
}

/// [`restart`], with `switch` as [`crate::render::ANEW`] for the new start. With a switch
/// the list of the title's pipelines and the blobs still queued are written
/// first, so that the new start's preload has every pipeline of this run.
fn restart_then(switch: Option<&str>) -> bool {
    restart_with(switch, None)
}

/// F1's benchmark (`crate::panels::f1::base::optimise`): ends this run and starts xiaohu-native again as profile `id`
/// (`XIAOHU_NATIVE_PROFILE`), the Benchmark profile or the player's own to go back to. False if the
/// new run could not be started.
pub(super) fn restart_as_profile(id: &str) -> bool {
    restart_full(None, None, Some(id))
}

/// [`restart_then`], and with `forget` that variable is not handed to the new start.
fn restart_with(switch: Option<&str>, forget: Option<&str>) -> bool {
    restart_full(switch, forget, None)
}

/// [`restart_with`], and with `profile` the new start plays as that profile.
fn restart_full(switch: Option<&str>, forget: Option<&str>, profile: Option<&str>) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let mut cmd = std::process::Command::new(exe);
    cmd.args(std::env::args_os().skip(1));
    if let Some(forget) = forget {
        cmd.env_remove(forget);
    }
    for var in SET_BY_MENU.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        cmd.env_remove(var);
    }
    // Set because of the Controls choice (a DualSense: PlayStation prompts): the new start
    // decides again from the menu, so a changed Controls row is not overruled.
    for var in SET_BY_CONTROLLER.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        cmd.env_remove(var);
    }
    if let Some(profile) = profile {
        cmd.env("XIAOHU_NATIVE_PROFILE", profile);
    }
    if let Some(switch) = switch {
        cmd.env(crate::render::ANEW, switch);
        crate::panels::f1::base::gpu::pipeline::save_pipeline_cache();
    }
    // The new process waits for this one to be gone, and this one ends without running exit
    // handlers beside the title's threads: `exit` crashed there on some PCs, leaving a crash
    // window and both games open.
    crate::panels::f1::base::modules::lifecycle::wait_for_us(&mut cmd);
    match cmd.spawn() {
        Ok(_) => {
            tracing::info!("settings       menu: restarting{}", switch.map(|s| format!(" (shaders: {s})")).unwrap_or_default());
            crate::panels::f1::base::modules::gameinput::shutdown();
            crate::panels::f1::base::gpu::flush_frame_csv_on_exit();
            crate::panels::f1::base::modules::lifecycle::end_for_restart()
        }
        Err(e) => {
            tracing::info!("settings       menu: restart not started ({e})");
            false
        }
    }
}
