//! JSON schema export of the F1 settings menu for the Xiaohu Launcher.
//!
//! Built directly from the same Rust tables the in-game F1 overlay uses
//! (`menu::PAGE0_LAYOUT`, `menu::PAD_LAYOUT`, `xiaohu_game::settings::SETTINGS`,
//! `super::EXTRAS`, and `super::victory_writes_for_opt`) so the launcher and F1
//! menu cannot drift apart. The controller's buttons, an editor in the menu, are
//! a row each here (`gameinput::bindings::BUTTONS`).

use std::collections::BTreeSet;
use std::fmt::Write as _;

use xiaohu_game::settings::{Page, SETTINGS, Setting, Slider, Target, When};

use super::file::victory_txt;
use super::menu::{PAD_LAYOUT, PAGE0_LAYOUT, Page0Item, UNREAD, opt_offered, section_fallback};
use super::{
    EXTRAS, ExtraDef, SWITCH_ROWS, choice_label_key, extra_choice_label_key, title_case_choice,
    victory_env_alias, victory_key_for_opt, victory_writes_for_opt,
};
use crate::modules::gameinput::bindings::{self, TargetAction};

struct PageSpec {
    id: &'static str,
    label_key: &'static str,
    label_fallback: &'static str,
    about_key: &'static str,
    about_fallback: String,
}

struct SectionSpec {
    id: String,
    page: &'static str,
    label_key: &'static str,
    label_fallback: String,
}

struct WritePair {
    key: String,
    value: String,
}

struct ClearRule {
    key: &'static str,
    when_value: &'static str,
}

struct MatchRule {
    key: &'static str,
    values: Vec<&'static str>,
}

struct ValueSpec {
    id: String,
    value: String,
    label_key: Option<&'static str>,
    label_detail_key: Option<&'static str>,
    label_detail_fallback: Option<String>,
    label_fallback: String,
    aliases: Vec<String>,
    writes: Vec<WritePair>,
    clear_if: Vec<ClearRule>,
    match_when: Vec<MatchRule>,
}

struct SettingSpec {
    id: &'static str,
    page: &'static str,
    section: Option<String>,
    section_label_key: Option<&'static str>,
    section_label_fallback: Option<String>,
    label_key: String,
    label_fallback: String,
    about_key: String,
    about_fallback: String,
    key: String,
    read_keys: Vec<String>,
    kind: &'static str,
    default_id: String,
    restart_needed: bool,
    /// The row is a bar of whole numbers, with the least and the most of them that
    /// can be asked for. `values` then names a few of them, for a launcher that
    /// knows no bar.
    slider: Option<(&'static Slider, u32, u32)>,
    values: Vec<ValueSpec>,
}

struct MenuSchema {
    pages: Vec<PageSpec>,
    sections: Vec<SectionSpec>,
    settings: Vec<SettingSpec>,
    /// Rows no longer shown ([`UNREAD`]) whose lines may still be in a player's
    /// file: not exported, but their keys stay the menu's.
    hidden: Vec<SettingSpec>,
    managed_keys: BTreeSet<String>,
}

fn section_id_from_key(sec_key: &str) -> String {
    sec_key
        .strip_prefix("menu.section.")
        .unwrap_or(sec_key)
        .to_owned()
}

fn push_unique_str(vec: &mut Vec<String>, s: impl Into<String>) {
    let val = s.into();
    if !vec.iter().any(|x| x.eq_ignore_ascii_case(&val)) {
        vec.push(val);
    }
}

fn opt_read_keys(def: &Setting, primary: &str) -> Vec<String> {
    let mut keys = vec![primary.to_owned()];
    match def.key {
        "resolution" => {
            push_unique_str(&mut keys, "XIAOHU_RESOLUTION");
            push_unique_str(&mut keys, "VICTORY_MENU_RES");
        }
        "frame_rate" => {
            push_unique_str(&mut keys, "XIAOHU_FRAME_RATE");
            push_unique_str(&mut keys, "VICTORY_FRAME_RATE");
            push_unique_str(&mut keys, "VICTORY_FPS_CAP");
            push_unique_str(&mut keys, "XIAOHU_FRAME_INTERVAL_MS");
        }
        "upscaler_mode" => {
            push_unique_str(&mut keys, "XIAOHU_UPSCALER_SCALE");
            push_unique_str(&mut keys, "VICTORY_UPSCALER_SCALE");
        }
        "upscaler_sharpening" => {
            push_unique_str(&mut keys, "XIAOHU_SHARPENING");
        }
        "frame_generation" => {
            push_unique_str(&mut keys, "XIAOHU_FRAME_GENERATION");
            push_unique_str(&mut keys, "VICTORY_FRAME_GENERATION");
            push_unique_str(&mut keys, "XIAOHU_FRAMEGEN");
            push_unique_str(&mut keys, "XIAOHU_FRAMEGEN_X");
        }
        "frame_generator" => {
            push_unique_str(&mut keys, "XIAOHU_FRAME_GENERATOR");
            push_unique_str(&mut keys, "VICTORY_FRAME_GENERATOR");
        }
        _ => {}
    }
    if let Some(env_var) = def.env {
        push_unique_str(&mut keys, env_var);
        if let Some(alias) = victory_env_alias(env_var) {
            push_unique_str(&mut keys, alias);
        }
    }
    keys
}

pub(super) fn extra_read_keys(def: &ExtraDef) -> Vec<String> {
    let mut keys = vec![def.victory_var.to_owned()];
    if let Some(x) = def.xiaohu_var {
        push_unique_str(&mut keys, x);
    }
    match def.key {
        "display_mode" => push_unique_str(&mut keys, "VICTORY_DISPLAY_MODE"),
        "fps_pill" => push_unique_str(&mut keys, "XIAOHU_FPS_LINE"),
        "perf_panel" => push_unique_str(&mut keys, "VICTORY_PERF_OVERLAY"),
        "mnk_mode" => push_unique_str(&mut keys, "XIAOHU_CONTROLS"),
        "mnk_preset" => push_unique_str(&mut keys, "VICTORY_MNK_PRESET"),
        "hdr" => push_unique_str(&mut keys, "VICTORY_HDR"),
        "hdr_peak" => push_unique_str(&mut keys, "VICTORY_HDR_MAX_NITS"),
        "hdr_paper_white" => push_unique_str(&mut keys, "VICTORY_HDR_PAPER_WHITE"),
        "ds5_icons" => {
            for k in [
                "VICTORY_DUALSENSE_ICONS",
                "VICTORY_DUALSENSE_PROMPTS",
                "VICTORY_PROMPTS",
                "XIAOHU_PROMPTS",
            ] {
                push_unique_str(&mut keys, k);
            }
        }
        "ds5_triggers" => {
            push_unique_str(&mut keys, "VICTORY_DUALSENSE_TRIGGERS");
            push_unique_str(&mut keys, "VICTORY_DS_TRIGGERS");
        }
        "ds_light" => {
            push_unique_str(&mut keys, "VICTORY_DUALSENSE_LIGHTBAR");
            push_unique_str(&mut keys, "VICTORY_DS5_LIGHTBAR");
        }
        _ => {}
    }
    keys
}

fn opt_choice_aliases(def: &Setting, choice_text: &str, primary_val: &str) -> Vec<String> {
    let mut aliases = Vec::new();
    push_unique_str(&mut aliases, primary_val);
    push_unique_str(&mut aliases, choice_text);
    // A value the option no longer offers, still in a player's file.
    for (_, old, _) in xiaohu_game::settings::RETIRED_VALUES
        .iter()
        .filter(|&&(key, _, new)| key == def.key && new == choice_text)
    {
        push_unique_str(&mut aliases, old.text);
        push_unique_str(&mut aliases, &old.value.to_string());
    }
    match def.key {
        "upscaler" => match choice_text {
            "off" => push_unique_str(&mut aliases, "0"),
            "dlss" => push_unique_str(&mut aliases, "1"),
            "fsr" => push_unique_str(&mut aliases, "2"),
            "xess" => push_unique_str(&mut aliases, "3"),
            _ => {}
        },
        "upscaler_mode" => match choice_text {
            "native" => {
                push_unique_str(&mut aliases, "dlaa");
                push_unique_str(&mut aliases, "1.0");
                push_unique_str(&mut aliases, "1");
            }
            "ultra quality" => {
                push_unique_str(&mut aliases, "ultraquality");
                push_unique_str(&mut aliases, "ultra_quality");
                push_unique_str(&mut aliases, "ultra-quality");
                push_unique_str(&mut aliases, "0.77");
            }
            "quality" => {
                push_unique_str(&mut aliases, "0.6667");
                push_unique_str(&mut aliases, "0.667");
            }
            "balanced" => push_unique_str(&mut aliases, "0.58"),
            "performance" => push_unique_str(&mut aliases, "0.5"),
            "ultra performance" => {
                push_unique_str(&mut aliases, "ultraperformance");
                push_unique_str(&mut aliases, "ultra_performance");
                push_unique_str(&mut aliases, "ultra-performance");
                push_unique_str(&mut aliases, "0.3333");
                push_unique_str(&mut aliases, "0.333");
            }
            _ => {}
        },
        "upscaler_sharpening" => match choice_text {
            "off" => {
                push_unique_str(&mut aliases, "0");
                push_unique_str(&mut aliases, "0.0");
            }
            "1" => push_unique_str(&mut aliases, "1.0"),
            _ => {}
        },
        "resolution" => match choice_text {
            "3840x2160" => {
                for a in ["4k", "2160", "2160p"] {
                    push_unique_str(&mut aliases, a);
                }
            }
            "2560x1440" => {
                for a in ["1440", "1440p", "1080to1440"] {
                    push_unique_str(&mut aliases, a);
                }
            }
            "1920x1080" => {
                for a in ["1080", "1080p"] {
                    push_unique_str(&mut aliases, a);
                }
            }
            "1664x936" => {
                for a in ["936", "936p"] {
                    push_unique_str(&mut aliases, a);
                }
            }
            "1280x720" => {
                for a in ["720", "720p"] {
                    push_unique_str(&mut aliases, a);
                }
            }
            _ => {}
        },
        "frame_generation" => match choice_text {
            "off" => {
                for a in ["0", "false", "no"] {
                    push_unique_str(&mut aliases, a);
                }
            }
            "2x" => {
                for a in ["1", "on", "true"] {
                    push_unique_str(&mut aliases, a);
                }
            }
            _ => {}
        },
        "frame_generator" => match choice_text {
            "dlss" => push_unique_str(&mut aliases, "1"),
            "fsr" => {
                for a in ["fsr3", "fsr4", "2"] {
                    push_unique_str(&mut aliases, a);
                }
            }
            "mvfg" => {
                for a in ["vfg", "3"] {
                    push_unique_str(&mut aliases, a);
                }
            }
            _ => {}
        },
        "frame_rate" => {
            if choice_text == "uncapped" {
                for a in ["1000", "off", "0"] {
                    push_unique_str(&mut aliases, a);
                }
            }
        }
        "reflex" => match choice_text {
            "off" => {
                push_unique_str(&mut aliases, "0");
                push_unique_str(&mut aliases, "false");
            }
            "on" => {
                push_unique_str(&mut aliases, "1");
                push_unique_str(&mut aliases, "true");
            }
            "boost" => push_unique_str(&mut aliases, "2"),
            _ => {}
        },
        "texture_detail" => match choice_text {
            "full" => push_unique_str(&mut aliases, "0"),
            "1 level down" => push_unique_str(&mut aliases, "1"),
            "2 levels down" => push_unique_str(&mut aliases, "2"),
            _ => {}
        },
        "first_person" | "nvapi_cvv" | "aniso_16" | "antilag2" | "frame_warp" | "dlss_nr" | "vsync" | "mfg_unlocker" => match choice_text {
            "off" => {
                for a in ["0", "false", "no"] {
                    push_unique_str(&mut aliases, a);
                }
                if matches!(def.key, "vsync" | "mfg_unlocker" | "frame_warp" | "dlss_nr" | "aniso_16") {
                    push_unique_str(&mut aliases, "");
                    push_unique_str(&mut aliases, "default");
                }
            }
            "on" => {
                for a in ["1", "true", "yes"] {
                    push_unique_str(&mut aliases, a);
                }
            }
            _ => {}
        },
        "view_menu" => match choice_text {
            "off" => {
                for a in ["0", "false", "no"] {
                    push_unique_str(&mut aliases, a);
                }
            }
            "on" => {
                for a in ["1", "true", "yes", "entry"] {
                    push_unique_str(&mut aliases, a);
                }
            }
            "order" => push_unique_str(&mut aliases, "2"),
            _ => {}
        },
        "weather" => match choice_text {
            "game" => {
                for a in ["0", "off"] {
                    push_unique_str(&mut aliases, a);
                }
            }
            "story" => {
                push_unique_str(&mut aliases, "chapters");
            }
            "varied" => {
                push_unique_str(&mut aliases, "classic");
            }
            _ => {}
        },
        _ => {
            if choice_text == "off" {
                push_unique_str(&mut aliases, "0");
            } else if choice_text == "on" {
                push_unique_str(&mut aliases, "1");
            }
        }
    }
    aliases
}

fn build_opt_spec(
    def: &'static Setting,
    page: &'static str,
    section: Option<&'static str>,
) -> SettingSpec {
    let primary_key = victory_key_for_opt(def.key);
    let read_keys = opt_read_keys(def, &primary_key);

    let (default_detail_key, default_detail_fallback) = match def.target.layer_default() {
        Some(ours) => match def.target {
            Target::Upscaler => (None, Some("DLSS / XeSS / FSR".to_owned())),
            Target::FrameGenerator => (None, Some("DLSS / FSR".to_owned())),
            _ => (choice_label_key(ours), Some(title_case_choice(ours))),
        },
        None => (Some("menu.value.title"), Some("Title".to_owned())),
    };

    let default_writes: Vec<WritePair> = victory_writes_for_opt(def.key, None)
        .into_iter()
        .map(|(key, value)| WritePair { key, value })
        .collect();
    let default_primary_val = default_writes
        .iter()
        .find(|w| w.key == primary_key)
        .map(|w| w.value.clone())
        .unwrap_or_default();
    let mut default_aliases = vec![default_primary_val.clone(), "default".to_owned()];
    if !default_primary_val.is_empty() {
        push_unique_str(&mut default_aliases, "");
    }
    if def.target == Target::Language {
        push_unique_str(&mut default_aliases, "auto");
        push_unique_str(&mut default_aliases, "system");
    }

    let default_label_fallback = match &default_detail_fallback {
        Some(detail) => format!("Default ({detail})"),
        None => "Default".to_owned(),
    };

    let is_toggle_opt = matches!(def.key, "antilag2" | "frame_warp" | "dlss_nr" | "vsync" | "mfg_unlocker" | "aniso_16");
    let mut values = Vec::with_capacity(def.choices.len() + usize::from(!is_toggle_opt));
    if !is_toggle_opt {
        values.push(ValueSpec {
            id: "default".to_owned(),
            value: default_primary_val,
            label_key: Some("menu.value.default"),
            label_detail_key: default_detail_key,
            label_detail_fallback: default_detail_fallback,
            label_fallback: default_label_fallback,
            aliases: default_aliases,
            writes: default_writes,
            clear_if: if def.key == "upscaler" {
                vec![ClearRule {
                    key: "VICTORY_MENU_DLSS",
                    when_value: "off",
                }]
            } else {
                Vec::new()
            },
            match_when: Vec::new(),
        });
    }

    let slider = def.slider().and_then(|bar| {
        let numbers = || def.choices.iter().filter_map(|c| c.text.parse::<u32>().ok());
        Some((bar, numbers().next()?, numbers().next_back()?))
    });
    // Of a bar's numbers the listed ones alone; what is no number always.
    let named = |text: &str| match (slider, text.parse::<u32>()) {
        (Some((bar, ..)), Ok(n)) => bar.listed.contains(&n),
        _ => true,
    };
    for choice in def.choices.iter().filter(|c| named(c.text)) {
        let writes: Vec<WritePair> = victory_writes_for_opt(def.key, Some(choice.text))
            .into_iter()
            .map(|(key, value)| WritePair { key, value })
            .collect();
        let primary_val = writes
            .iter()
            .find(|w| w.key == primary_key)
            .map(|w| w.value.clone())
            .unwrap_or_else(|| choice.text.to_owned());

        let (label_key, label_fallback) = if def.target == Target::Language {
            (
                None,
                xiaohu_core::i18n::language_name(choice.text)
                    .unwrap_or(choice.text)
                    .to_owned(),
            )
        } else {
            (choice_label_key(choice.text), title_case_choice(choice.text))
        };

        let clear_if = if def.key == "upscaler" && choice.text != "off" {
            vec![ClearRule {
                key: "VICTORY_MENU_DLSS",
                when_value: "off",
            }]
        } else {
            Vec::new()
        };

        let match_when = if def.key == "upscaler" {
            match choice.text {
                "fsr" => vec![MatchRule {
                    key: "VICTORY_PC_FSR",
                    values: vec!["1", "on", "true", "yes"],
                }],
                "off" => vec![MatchRule {
                    key: "VICTORY_MENU_DLSS",
                    values: vec!["off", "0"],
                }],
                _ => Vec::new(),
            }
        } else if def.key == "vsync" && choice.text == "on" {
            vec![
                MatchRule {
                    key: "XIAOHU_TEARING",
                    values: vec!["0", "off", "false", "no"],
                },
                MatchRule {
                    key: "VICTORY_TEARING",
                    values: vec!["0", "off", "false", "no"],
                },
            ]
        } else {
            Vec::new()
        };

        let mut aliases = opt_choice_aliases(def, choice.text, &primary_val);
        if is_toggle_opt && choice.text == "off" {
            push_unique_str(&mut aliases, "");
            push_unique_str(&mut aliases, "default");
        }

        values.push(ValueSpec {
            id: choice.text.to_owned(),
            value: primary_val.clone(),
            label_key,
            label_detail_key: None,
            label_detail_fallback: None,
            label_fallback,
            aliases,
            writes,
            clear_if,
            match_when,
        });
    }

    SettingSpec {
        id: def.key,
        page,
        section: section.map(section_id_from_key),
        section_label_key: section,
        section_label_fallback: section.map(|k| section_fallback(k).to_owned()),
        label_key: format!("setting.{}.label", def.key),
        label_fallback: def.label.to_owned(),
        about_key: format!("setting.{}.about", def.key),
        about_fallback: def.about.to_owned(),
        key: primary_key,
        read_keys,
        kind: if is_toggle_opt { "toggle" } else { "choice" },
        default_id: if is_toggle_opt {
            "off".to_owned()
        } else {
            "default".to_owned()
        },
        restart_needed: matches!(def.when, When::Start(_)),
        slider,
        values,
    }
}

fn build_extra_spec(
    def: &'static ExtraDef,
    page: &'static str,
    section: Option<&'static str>,
) -> SettingSpec {
    let mut values = Vec::with_capacity(def.choices.len());
    for &(ini_val, vic_val, disp) in def.choices {
        let label_key = extra_choice_label_key(disp);
        let label_fallback = match label_key {
            Some("look.display.automatic" | "look.display.windowed" | "look.display.borderless") => disp.to_owned(),
            Some(_) => title_case_choice(disp),
            None => disp.to_owned(),
        };
        let mut aliases = Vec::new();
        push_unique_str(&mut aliases, vic_val);
        push_unique_str(&mut aliases, ini_val);
        push_unique_str(&mut aliases, disp);
        if def.key == "display_mode" && ini_val == "borderless" {
            for a in [
                "borderless-fullscreen",
                "borderless_fullscreen",
                "fullscreen",
                "exclusive",
            ] {
                push_unique_str(&mut aliases, a);
            }
        }
        if def.key == "display_mode" && ini_val == "automatic" {
            for a in ["auto", "default"] {
                push_unique_str(&mut aliases, a);
            }
        }
        if def.key == "display_mode" && ini_val == "windowed" {
            // The empty line older versions wrote for "Window".
            for a in ["window", ""] {
                push_unique_str(&mut aliases, a);
            }
        }
        if def.key == "mnk_preset" && ini_val == "suggested" {
            // `default` used to mean Modern PC; it now names the default
            // preset (Suggested). Modern PC has its own value, `modern`.
            push_unique_str(&mut aliases, "default");
        }
        if def.key == "hdr_paper_white" && ini_val == "default" {
            push_unique_str(&mut aliases, "150");
        }
        if def.key == "graphics_preset" {
            push_unique_str(&mut aliases, if ini_val == "low" { "7c3f7b63" } else { "default" });
        }
        if def.key == "skip_intro" {
            match ini_val {
                "auto" => push_unique_str(&mut aliases, "default"),
                "on" => {
                    for a in ["1", "true", "yes"] {
                        push_unique_str(&mut aliases, a);
                    }
                }
                "off" => {
                    for a in ["0", "false", "no"] {
                        push_unique_str(&mut aliases, a);
                    }
                }
                _ => {}
            }
        }
        if def.key == "mnk_mode" {
            match ini_val {
                "off" => {
                    for a in ["false", "no", "pad", "controller", "gamepad"] {
                        push_unique_str(&mut aliases, a);
                    }
                }
                "on" => {
                    for a in ["true", "yes", "mnk", "kbm", "auto", "default"] {
                        push_unique_str(&mut aliases, a);
                    }
                }
                _ => {}
            }
        }
        if def.key == "ds5_icons" {
            match ini_val {
                "off" => {
                    for a in ["false", "no", "xbox"] {
                        push_unique_str(&mut aliases, a);
                    }
                }
                "on" => {
                    for a in ["true", "yes", "playstation", "ps", "dualsense"] {
                        push_unique_str(&mut aliases, a);
                    }
                }
                "auto" => push_unique_str(&mut aliases, "default"),
                _ => {}
            }
        }
        if def.key == "ps_input" {
            let more: &[&str] = match ini_val {
                "direct" => &["both", "on"],
                "xbox" => &["off"],
                _ => &["default"],
            };
            for &a in more {
                push_unique_str(&mut aliases, a);
            }
        }
        if ini_val == "off" && crate::modules::gameinput::feel::PERCENT_ROWS.contains(&def.key) {
            push_unique_str(&mut aliases, "0");
        }
        if def.is_toggle || SWITCH_ROWS.contains(&def.key) {
            if matches!(ini_val, "off" | "normal") {
                for a in ["0", "off", "false", "no"] {
                    push_unique_str(&mut aliases, a);
                }
            } else if matches!(ini_val, "on" | "more") {
                for a in ["1", "on", "true", "yes"] {
                    push_unique_str(&mut aliases, a);
                }
            }
            if def.key == "fast_detail" && ini_val == "on" {
                push_unique_str(&mut aliases, "2");
            }
            if def.key == "fg_by_load" && ini_val == "on" {
                push_unique_str(&mut aliases, "auto");
                push_unique_str(&mut aliases, "monitor");
            }
            if def.key == "road_ahead" && ini_val == "on" {
                for a in ["2", "2.5", "3", "3.5", "4"] {
                    push_unique_str(&mut aliases, a);
                }
            }
            if def.key == "steady_shadows" && ini_val == "on" {
                // Set by hand, the switch has a stronger mode.
                push_unique_str(&mut aliases, "2");
                push_unique_str(&mut aliases, "strong");
            }
        }
        values.push(ValueSpec {
            id: ini_val.to_owned(),
            value: vic_val.to_owned(),
            label_key,
            label_detail_key: None,
            label_detail_fallback: None,
            label_fallback,
            aliases,
            writes: vec![WritePair {
                key: def.victory_var.to_owned(),
                value: vic_val.to_owned(),
            }],
            clear_if: Vec::new(),
            match_when: Vec::new(),
        });
    }

    let default_id = def
        .choices
        .get(def.default_idx)
        .map_or("off", |c| c.0)
        .to_owned();

    SettingSpec {
        id: def.key,
        page,
        section: section.map(section_id_from_key),
        section_label_key: section,
        section_label_fallback: section.map(|k| section_fallback(k).to_owned()),
        label_key: def.label_key.to_owned(),
        label_fallback: def.label_fallback.to_owned(),
        about_key: def.about_key.to_owned(),
        about_fallback: def.about_fallback.to_owned(),
        key: def.victory_var.to_owned(),
        read_keys: extra_read_keys(def),
        kind: if def.is_toggle { "toggle" } else { "choice" },
        default_id,
        restart_needed: !def.live,
        slider: None,
        values,
    }
}

/// The launcher's row for one of the controller's buttons: the menu's editor
/// (`menu::Action::PadBindingsEditor`) offers the same actions and keeps the
/// choice in the same line.
fn build_button_spec(def: &'static bindings::ButtonDef, page: &'static str, section: &'static str) -> SettingSpec {
    let values = bindings::menu_action_choices()
        .iter()
        .map(|&action| {
            let id = action.to_ini_value();
            // The button's own action is an empty line.
            let value = if action == TargetAction::Default { String::new() } else { id.clone() };
            let (label_key, detail, label_fallback) = match action {
                TargetAction::Default => ("pad_bind.action.default", None, "Default".to_owned()),
                TargetAction::Disabled => ("pad_bind.action.none", None, "Nothing".to_owned()),
                TargetAction::Menu => ("pad_bind.action.menu", None, "F1 Menu".to_owned()),
                TargetAction::PerfPanel => ("pad_bind.action.perf_panel", None, "Perf Panel (F9)".to_owned()),
                TargetAction::FirstPerson => ("pad_bind.action.first_person", None, "First Person (F7)".to_owned()),
                TargetAction::PadButton(bit) => {
                    let to = bindings::BUTTONS.iter().find(|b| b.bit == bit).unwrap_or(&bindings::BUTTONS[0]);
                    (to.label_key, None, to.fallback_label.to_owned())
                }
                TargetAction::Key(vk) => {
                    let key = bindings::display_key_name(vk);
                    let label = format!("Key: {key}");
                    ("pad_bind.action.key", Some(key), label)
                }
            };
            let mut aliases = vec![value.clone(), id.clone()];
            aliases.dedup();
            ValueSpec {
                id,
                value: value.clone(),
                label_key: Some(label_key),
                label_detail_key: None,
                label_detail_fallback: detail,
                label_fallback,
                aliases,
                writes: vec![WritePair { key: def.var.to_owned(), value }],
                clear_if: Vec::new(),
                match_when: Vec::new(),
            }
        })
        .collect();
    // XInput has no such buttons: an Xbox controller's never reach a game.
    let (about_key, about_fallback) = if def.bit & bindings::EXTRA_BITS != 0 {
        (
            "pad_bind.row.about_not_xbox",
            "What this button does in the game. Default is its own action. Not on Xbox controllers: Windows does \
             not pass this button on to games. The paddles and the Share button are set in the Xbox Accessories app.",
        )
    } else {
        ("pad_bind.row.about", "What this button does in the game. Default is its own action.")
    };
    SettingSpec {
        id: def.row,
        page,
        section: Some(section_id_from_key(section)),
        section_label_key: Some(section),
        section_label_fallback: Some(section_fallback(section).to_owned()),
        label_key: def.label_key.to_owned(),
        label_fallback: def.fallback_label.to_owned(),
        about_key: about_key.to_owned(),
        about_fallback: about_fallback.to_owned(),
        key: def.var.to_owned(),
        read_keys: vec![def.var.to_owned(), bindings::alias_var(def.var)],
        kind: "choice",
        default_id: TargetAction::Default.to_ini_value(),
        restart_needed: false,
        slider: None,
        values,
    }
}

/// Walks a page laid out by hand: its rows with an exported setting, under the
/// section each stands in. A section with no such row is left out.
fn add_layout(
    page: &'static str,
    layout: &[Page0Item],
    sections: &mut Vec<SectionSpec>,
    settings: &mut Vec<SettingSpec>,
) {
    let mut cur_section: Option<&'static str> = None;
    for &item in layout {
        let rows: Vec<SettingSpec> = match item {
            Page0Item::Section(sec_key) => {
                cur_section = Some(sec_key);
                continue;
            }
            Page0Item::Opt(key) if opt_offered(key) => {
                SETTINGS.iter().filter(|s| s.key == key).take(1).map(|def| build_opt_spec(def, page, cur_section)).collect()
            }
            Page0Item::Extra(key) => {
                EXTRAS.iter().filter(|e| e.key == key).take(1).map(|def| build_extra_spec(def, page, cur_section)).collect()
            }
            Page0Item::Action(super::menu::Action::PadBindingsEditor) => cur_section.map_or_else(Vec::new, |section| {
                bindings::BUTTONS.iter().map(|def| build_button_spec(def, page, section)).collect()
            }),
            Page0Item::Opt(_) | Page0Item::Action(_) => Vec::new(),
        };
        if rows.is_empty() {
            continue;
        }
        if let Some(sec_key) = cur_section
            && !sections.iter().any(|s| s.label_key == sec_key)
        {
            sections.push(SectionSpec {
                id: section_id_from_key(sec_key),
                page,
                label_key: sec_key,
                label_fallback: section_fallback(sec_key).to_owned(),
            });
        }
        settings.extend(rows);
    }
}

fn build_schema() -> MenuSchema {
    let pages = vec![
        PageSpec {
            id: "xiaohu",
            label_key: "menu.page.xiaohu",
            label_fallback: "Xiaohu",
            about_key: "menu.page_about.xiaohu",
            about_fallback: format!(
                "{} — Upscaling, Frame Gen, Overlays, DualSense & Saves.",
                xiaohu_core::version::brand()
            ),
        },
        PageSpec {
            id: "controller",
            label_key: "menu.page.controller",
            label_fallback: "Controller",
            about_key: "menu.page_about.controller",
            about_fallback: "Sticks, vibration, PlayStation controllers and what each button does.".to_owned(),
        },
        PageSpec {
            id: "picture",
            label_key: "menu.page.picture",
            label_fallback: "Picture",
            about_key: "menu.page_about.picture",
            about_fallback: "Read in the title's code.".to_owned(),
        },
        PageSpec {
            id: "untested",
            label_key: "menu.page.untested",
            label_fallback: "Untested",
            about_key: "menu.page_about.untested",
            about_fallback: "Read by the title; their effect on this host is not known.".to_owned(),
        },
    ];

    let mut sections: Vec<SectionSpec> = Vec::new();
    let mut settings: Vec<SettingSpec> = Vec::new();

    // Page 0 (Xiaohu curated) and the controller's: the menu's own layouts.
    add_layout("xiaohu", PAGE0_LAYOUT, &mut sections, &mut settings);
    add_layout("controller", PAD_LAYOUT, &mut sections, &mut settings);

    // Page 1 (Picture): exact same filter & order as `menu::entries_for_page(s, 1)`.
    for def in SETTINGS.iter().filter(|s| s.page == Page::Picture && opt_offered(s.key)) {
        settings.push(build_opt_spec(def, "picture", None));
    }

    // Page 2 (Untested): exact same filter & order as `menu::entries_for_page(s, 2)`.
    for def in SETTINGS.iter().filter(|s| s.page == Page::Untested && opt_offered(s.key)) {
        settings.push(build_opt_spec(def, "untested", None));
    }
    let hidden: Vec<SettingSpec> = SETTINGS
        .iter()
        .filter(|s| UNREAD.contains(&s.key))
        .map(|def| build_opt_spec(def, "untested", None))
        .collect();

    let mut managed_keys = BTreeSet::new();
    for s in settings.iter().chain(&hidden) {
        managed_keys.insert(s.key.clone());
        for v in &s.values {
            for w in &v.writes {
                managed_keys.insert(w.key.clone());
            }
            for c in &v.clear_if {
                managed_keys.insert(c.key.to_owned());
            }
        }
    }

    MenuSchema {
        pages,
        sections,
        settings,
        hidden,
        managed_keys,
    }
}

fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn push_opt_str(out: &mut String, opt: Option<&str>) {
    match opt {
        Some(s) => push_json_str(out, s),
        None => out.push_str("null"),
    }
}

/// Returns the sorted set of `victory-settings.txt` keys owned by the F1 menu.
pub(super) fn managed_keys() -> Vec<String> {
    let mut keys = build_schema().managed_keys;
    for legacy in [
        "VICTORY_MENU_CONSOLE",
        "VICTORY_MENU_RES",
        "VICTORY_MENU_DLSS",
        "VICTORY_MENU_FRAMEGEN",
        "VICTORY_MENU_FG_TYPE",
        "VICTORY_MENU_FPS",
    ] {
        keys.insert(legacy.to_owned());
    }
    keys.into_iter().collect()
}

/// Every menu row's variables: its key and the aliases read for it. V-Sync's
/// also has the tearing switches, which win over it at startup.
pub(super) fn row_keys() -> Vec<Vec<String>> {
    let schema = build_schema();
    schema
        .settings
        .into_iter()
        .chain(schema.hidden)
        .map(|s| {
            let mut keys = s.read_keys;
            if s.id == "vsync" {
                for k in [
                    "XIAOHU_TEARING",
                    "VICTORY_TEARING",
                    "XIAOHU_NO_TEARING",
                    "VICTORY_NO_TEARING",
                ] {
                    push_unique_str(&mut keys, k);
                }
            }
            keys
        })
        .collect()
}

/// The `victory-settings.txt` keys "Reset to Defaults" removes: the menu's own
/// and the aliases read for its rows, which would bring the old value back.
/// Lines that belong to no row (paths, diagnostics) stay, and so do the
/// controller's ([`victory_txt::is_controller_line`]).
pub(super) fn all_reset_keys() -> Vec<String> {
    let mut keys: BTreeSet<String> = managed_keys().into_iter().collect();
    keys.extend(row_keys().into_iter().flatten());
    keys.retain(|key| !victory_txt::is_controller_line(key));
    keys.into_iter().collect()
}

/// Serializes the F1 settings menu definition to JSON for `victory.exe settings-schema`.
pub fn menu_schema_json() -> String {
    let schema = build_schema();
    let mut out = String::with_capacity(64 * 1024);
    out.push_str("{\n");
    out.push_str("  \"version\": 1,\n");
    // For the ends and the stops of the sliders that go by it.
    let _ = writeln!(out, "  \"screen_hz\": {},", xiaohu_gpu::main_screen_hz());
    out.push_str("  \"header\": ");
    push_json_str(&mut out, victory_txt::header());
    out.push_str(",\n");

    // pages
    out.push_str("  \"pages\": [\n");
    for (i, p) in schema.pages.iter().enumerate() {
        out.push_str("    {\"id\": ");
        push_json_str(&mut out, p.id);
        out.push_str(", \"label_key\": ");
        push_json_str(&mut out, p.label_key);
        out.push_str(", \"label_fallback\": ");
        push_json_str(&mut out, p.label_fallback);
        out.push_str(", \"about_key\": ");
        push_json_str(&mut out, p.about_key);
        out.push_str(", \"about_fallback\": ");
        push_json_str(&mut out, &p.about_fallback);
        out.push('}');
        if i + 1 < schema.pages.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str("  ],\n");

    // sections
    out.push_str("  \"sections\": [\n");
    for (i, sec) in schema.sections.iter().enumerate() {
        out.push_str("    {\"id\": ");
        push_json_str(&mut out, &sec.id);
        out.push_str(", \"page\": ");
        push_json_str(&mut out, sec.page);
        out.push_str(", \"label_key\": ");
        push_json_str(&mut out, sec.label_key);
        out.push_str(", \"label_fallback\": ");
        push_json_str(&mut out, &sec.label_fallback);
        out.push('}');
        if i + 1 < schema.sections.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str("  ],\n");

    // managed_keys
    out.push_str("  \"managed_keys\": [");
    for (i, k) in schema.managed_keys.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        push_json_str(&mut out, k);
    }
    out.push_str("],\n");

    // settings
    out.push_str("  \"settings\": [\n");
    for (si, s) in schema.settings.iter().enumerate() {
        out.push_str("    {\n");
        out.push_str("      \"id\": ");
        push_json_str(&mut out, s.id);
        out.push_str(",\n      \"page\": ");
        push_json_str(&mut out, s.page);
        out.push_str(",\n      \"section\": ");
        push_opt_str(&mut out, s.section.as_deref());
        out.push_str(",\n      \"section_label_key\": ");
        push_opt_str(&mut out, s.section_label_key);
        out.push_str(",\n      \"section_label_fallback\": ");
        push_opt_str(&mut out, s.section_label_fallback.as_deref());
        out.push_str(",\n      \"label_key\": ");
        push_json_str(&mut out, &s.label_key);
        out.push_str(",\n      \"label_fallback\": ");
        push_json_str(&mut out, &s.label_fallback);
        out.push_str(",\n      \"about_key\": ");
        push_json_str(&mut out, &s.about_key);
        out.push_str(",\n      \"about_fallback\": ");
        push_json_str(&mut out, &s.about_fallback);
        out.push_str(",\n      \"key\": ");
        push_json_str(&mut out, &s.key);
        out.push_str(",\n      \"read_keys\": [");
        for (ri, rk) in s.read_keys.iter().enumerate() {
            if ri > 0 {
                out.push_str(", ");
            }
            push_json_str(&mut out, rk);
        }
        out.push_str("],\n      \"kind\": ");
        push_json_str(&mut out, s.kind);
        out.push_str(",\n      \"default\": ");
        push_json_str(&mut out, &s.default_id);
        out.push_str(",\n      \"restart_needed\": ");
        out.push_str(if s.restart_needed { "true" } else { "false" });
        if let Some((bar, from, to)) = s.slider {
            let _ = write!(
                out,
                ",\n      \"slider\": {{\"least\": {}, \"most\": {}, \"by_screen\": {}, \"stops\": {:?}, \"big_step\": {}, \"from\": {from}, \"to\": {to}}}",
                bar.least, bar.most, bar.by_screen, bar.stops, bar.big_step
            );
        }
        out.push_str(",\n      \"values\": [\n");
        for (vi, v) in s.values.iter().enumerate() {
            out.push_str("        {\"id\": ");
            push_json_str(&mut out, &v.id);
            out.push_str(", \"value\": ");
            push_json_str(&mut out, &v.value);
            out.push_str(", \"label_key\": ");
            push_opt_str(&mut out, v.label_key);
            out.push_str(", \"label_detail_key\": ");
            push_opt_str(&mut out, v.label_detail_key);
            out.push_str(", \"label_detail_fallback\": ");
            push_opt_str(&mut out, v.label_detail_fallback.as_deref());
            out.push_str(", \"label_fallback\": ");
            push_json_str(&mut out, &v.label_fallback);
            out.push_str(", \"aliases\": [");
            for (ai, a) in v.aliases.iter().enumerate() {
                if ai > 0 {
                    out.push_str(", ");
                }
                push_json_str(&mut out, a);
            }
            out.push_str("], \"writes\": [");
            for (wi, w) in v.writes.iter().enumerate() {
                if wi > 0 {
                    out.push_str(", ");
                }
                out.push_str("{\"key\": ");
                push_json_str(&mut out, &w.key);
                out.push_str(", \"value\": ");
                push_json_str(&mut out, &w.value);
                out.push('}');
            }
            out.push(']');
            if !v.clear_if.is_empty() {
                out.push_str(", \"clear_if\": [");
                for (ci, c) in v.clear_if.iter().enumerate() {
                    if ci > 0 {
                        out.push_str(", ");
                    }
                    out.push_str("{\"key\": ");
                    push_json_str(&mut out, c.key);
                    out.push_str(", \"when_value\": ");
                    push_json_str(&mut out, c.when_value);
                    out.push('}');
                }
                out.push(']');
            }
            if !v.match_when.is_empty() {
                out.push_str(", \"match_when\": [");
                for (mi, m) in v.match_when.iter().enumerate() {
                    if mi > 0 {
                        out.push_str(", ");
                    }
                    out.push_str("{\"key\": ");
                    push_json_str(&mut out, m.key);
                    out.push_str(", \"values\": [");
                    for (mvi, mv) in m.values.iter().enumerate() {
                        if mvi > 0 {
                            out.push_str(", ");
                        }
                        push_json_str(&mut out, mv);
                    }
                    out.push_str("]}");
                }
                out.push(']');
            }
            out.push('}');
            if vi + 1 < s.values.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("      ]\n    }");
        if si + 1 < schema.settings.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str("  ]\n");
    out.push_str("}\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::file::File;
    use crate::settings::menu::{self, Entry, Menu};
    use crate::settings::{ExtraOpt, Opt, State};
    use std::path::PathBuf;

    fn test_state() -> State {
        State {
            path: PathBuf::new(),
            file: File::parse(""),
            opts: SETTINGS
                .iter()
                .map(|def| Opt {
                    def,
                    wanted: None,
                    running: None,
                    running_env: None,
                    queued: None,
                    title: None,
                    env: None,
                    source: super::super::Source::Default,
                })
                .collect(),
            extras: EXTRAS
                .iter()
                .map(|def| ExtraOpt {
                    def,
                    wanted: def.default_idx,
                    running: def.default_idx,
                    env_fixed: None,
                    source: super::super::Source::Default,
                })
                .collect(),
            unknown_keys: Vec::new(),
            menu: Menu::default(),
            manager: None,
            live: true,
            applied: false,
        }
    }

    #[test]
    fn every_f1_menu_entry_appears_in_schema_in_exact_order() {
        let state = test_state();
        let schema = build_schema();
        let json = menu_schema_json();

        let page_ids = ["xiaohu", "picture", "untested", "controller"];
        for (page_idx, page_id) in page_ids.iter().enumerate() {
            let expected: Vec<&str> = menu::entries_for_page(&state, page_idx)
                .into_iter()
                .filter_map(|e| match e {
                    Entry::Opt(i) => Some(state.opts[i].def.key),
                    Entry::Extra(i) => Some(state.extras[i].def.key),
                    Entry::Section(_) | Entry::Action(_) => None,
                })
                .collect();
            let actual: Vec<&str> = schema
                .settings
                .iter()
                .filter(|s| s.page == *page_id)
                .map(|s| s.id)
                // A row each here, one editor in the menu.
                .filter(|id| !bindings::is_controller_key(id))
                .collect();
            assert_eq!(
                actual, expected,
                "schema entries for page {page_id} must match F1 menu in exact order"
            );
            for id in &expected {
                let needle = format!("\"id\": \"{id}\"");
                assert!(json.contains(&needle), "JSON output missing entry {id}");
            }
        }

        // Every EXTRA and every SETTINGS entry must appear at least once.
        for ex in EXTRAS {
            assert!(
                schema.settings.iter().any(|s| s.id == ex.key),
                "EXTRA {} missing from schema",
                ex.key
            );
            assert!(
                schema.managed_keys.contains(ex.victory_var),
                "EXTRA var {} missing from managed_keys",
                ex.victory_var
            );
        }
        for opt in SETTINGS {
            assert_eq!(
                schema.settings.iter().any(|s| s.id == opt.key),
                !UNREAD.contains(&opt.key),
                "SETTINGS {}: a row for every setting but those nothing reads",
                opt.key
            );
            let k = victory_key_for_opt(opt.key);
            assert!(
                schema.managed_keys.contains(&k),
                "SETTINGS key {k} missing from managed_keys"
            );
        }

        // The frame-rate cap says that it is a bar, and names the choices of the older versions.
        for cap in schema.settings.iter().filter(|s| s.id == "frame_rate") {
            assert_eq!(cap.slider.map(|(_, from, to)| (from, to)), Some((10, 999)));
            let ids: Vec<&str> = cap.values.iter().map(|v| v.id.as_str()).collect();
            assert_eq!(ids, ["default", "15", "20", "25", "30", "40", "60", "90", "120", "uncapped"]);
            assert_eq!(cap.kind, "choice");
        }
        assert!(json.contains(
            "\"slider\": {\"least\": 30, \"most\": 240, \"by_screen\": true, \"stops\": [30, 60, 120], \"big_step\": 10, \"from\": 10, \"to\": 999}"
        ));
        assert!(schema.settings.iter().all(|s| s.slider.is_some() == (s.id == "frame_rate")));

        // V-Sync must export as a toggle (default off, restart_needed=true) with XIAOHU_TEARING=0 fallback match.
        let vsync = schema
            .settings
            .iter()
            .find(|s| s.id == "vsync" && s.page == "xiaohu")
            .expect("vsync in xiaohu page schema");
        assert_eq!(vsync.kind, "toggle");
        assert_eq!(vsync.default_id, "off");
        assert!(vsync.restart_needed);
        assert_eq!(vsync.key, "XIAOHU_VSYNC");
        assert_eq!(vsync.section.as_deref(), Some("display"));
        let on_val = vsync
            .values
            .iter()
            .find(|v| v.id == "on")
            .expect("vsync on value");
        assert!(
            on_val
                .match_when
                .iter()
                .any(|m| m.key == "XIAOHU_TEARING" && m.values.contains(&"0"))
        );

        // Weather must export on the curated display section and picture page, restart_needed=true, game/story/varied.
        let weather = schema
            .settings
            .iter()
            .find(|s| s.id == "weather" && s.page == "xiaohu")
            .expect("weather in xiaohu page schema");
        assert!(weather.restart_needed);
        assert_eq!(weather.key, "XIAOHU_WEATHER");
        assert_eq!(weather.section.as_deref(), Some("display"));
        assert!(weather.values.iter().any(|v| v.id == "game"));
        assert!(weather.values.iter().any(|v| v.id == "story"));
        assert!(weather.values.iter().any(|v| v.id == "varied"));

        // MFG unlocker must export right next to frame_generation in the framegen section,
        // as a default-off, restart-only toggle writing XIAOHU_MFG_UNLOCKER and reading both aliases.
        let fg_idx = schema
            .settings
            .iter()
            .position(|s| s.id == "frame_generation" && s.page == "xiaohu")
            .expect("frame_generation in xiaohu page schema");
        let mfg = &schema.settings[fg_idx + 1];
        assert_eq!(mfg.id, "mfg_unlocker");
        assert_eq!(mfg.page, "xiaohu");
        assert_eq!(mfg.section.as_deref(), Some("framegen"));
        assert_eq!(mfg.kind, "toggle");
        assert_eq!(mfg.default_id, "off");
        assert!(mfg.restart_needed);
        assert_eq!(mfg.key, "XIAOHU_MFG_UNLOCKER");
        assert_eq!(mfg.read_keys, vec!["XIAOHU_MFG_UNLOCKER", "VICTORY_MFG_UNLOCKER"]);
        assert_eq!(mfg.values.len(), 2);
        assert_eq!(mfg.values[0].id, "off");
        assert_eq!(mfg.values[0].value, "0");
        assert_eq!(mfg.values[1].id, "on");
        assert_eq!(mfg.values[1].value, "1");
    }

    #[test]
    fn hdr_rows_export_after_vsync_default_off_restart_only() {
        let schema = build_schema();
        let at = |id: &str| {
            schema
                .settings
                .iter()
                .position(|s| s.id == id && s.page == "xiaohu")
                .unwrap_or_else(|| panic!("{id} in xiaohu page schema"))
        };
        let vsync = at("vsync");
        assert_eq!([at("hdr"), at("hdr_peak"), at("hdr_paper_white")], [vsync + 1, vsync + 2, vsync + 3]);

        let hdr = &schema.settings[at("hdr")];
        assert_eq!(hdr.section.as_deref(), Some("display"));
        assert_eq!(hdr.kind, "toggle");
        assert_eq!(hdr.default_id, "off");
        assert!(hdr.restart_needed);
        assert_eq!(hdr.key, "XIAOHU_HDR");
        assert_eq!(hdr.read_keys, vec!["XIAOHU_HDR", "VICTORY_HDR"]);
        assert_eq!(hdr.values[0].value, "0");
        assert_eq!(hdr.values[1].value, "1");
        assert!(hdr.about_fallback.contains("Windows HDR must be on"));

        let peak = &schema.settings[at("hdr_peak")];
        assert_eq!(peak.kind, "choice");
        assert_eq!(peak.default_id, "auto");
        assert!(peak.restart_needed);
        assert_eq!(peak.key, "XIAOHU_HDR_MAX_NITS");
        assert_eq!(peak.read_keys, vec!["XIAOHU_HDR_MAX_NITS", "VICTORY_HDR_MAX_NITS"]);
        // Auto writes nothing (the display's own peak).
        assert_eq!(peak.values[0].writes[0].key, "XIAOHU_HDR_MAX_NITS");
        assert_eq!(peak.values[0].writes[0].value, "");
        assert!(peak.values.iter().any(|v| v.id == "1000" && v.value == "1000"));

        let pw = &schema.settings[at("hdr_paper_white")];
        assert_eq!(pw.default_id, "default");
        assert!(pw.restart_needed);
        assert_eq!(pw.key, "XIAOHU_HDR_PAPER_WHITE");
        let def = pw.values.iter().find(|v| v.id == "default").unwrap();
        assert_eq!(def.value, "");
        assert!(def.aliases.iter().any(|a| a == "150"));
        // Every number offered is inside what the runtime accepts (80..=500).
        for v in pw.values.iter().filter(|v| !v.value.is_empty()) {
            let n: f32 = v.value.parse().unwrap();
            assert!((80.0..=500.0).contains(&n), "{}", v.value);
        }
        for v in peak.values.iter().filter(|v| !v.value.is_empty()) {
            let n: f32 = v.value.parse().unwrap();
            assert!((200.0..=10_000.0).contains(&n), "{}", v.value);
        }
        assert!(schema.managed_keys.contains("XIAOHU_HDR"));
        assert!(schema.managed_keys.contains("XIAOHU_HDR_MAX_NITS"));
        assert!(schema.managed_keys.contains("XIAOHU_HDR_PAPER_WHITE"));
    }

    #[test]
    fn every_schema_label_key_exists_in_english_locale() {
        let _lang_lock = super::super::I18N_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        xiaohu_core::i18n::set_language(Some("en"));
        let schema = build_schema();
        for p in &schema.pages {
            assert!(
                xiaohu_core::i18n::lookup(p.label_key).is_some(),
                "missing locale key {}",
                p.label_key
            );
            assert!(
                xiaohu_core::i18n::lookup(p.about_key).is_some(),
                "missing locale key {}",
                p.about_key
            );
        }
        for sec in &schema.sections {
            assert!(
                xiaohu_core::i18n::lookup(sec.label_key).is_some(),
                "missing locale key {}",
                sec.label_key
            );
        }
        for s in &schema.settings {
            assert!(
                xiaohu_core::i18n::lookup(&s.label_key).is_some(),
                "missing locale key {} for {}",
                s.label_key,
                s.id
            );
            assert!(
                xiaohu_core::i18n::lookup(&s.about_key).is_some(),
                "missing locale key {} for {}",
                s.about_key,
                s.id
            );
            assert!(
                s.values.iter().any(|v| v.id == s.default_id),
                "default {} not in values for {}",
                s.default_id,
                s.id
            );
            for v in &s.values {
                if let Some(k) = v.label_key {
                    assert!(
                        xiaohu_core::i18n::lookup(k).is_some(),
                        "missing choice locale key {k} on {}",
                        s.id
                    );
                }
                if let Some(k) = v.label_detail_key {
                    assert!(
                        xiaohu_core::i18n::lookup(k).is_some(),
                        "missing choice detail locale key {k} on {}",
                        s.id
                    );
                }
            }
        }
    }

    #[test]
    fn the_launcher_shows_a_saved_ultra_global_illumination_as_high() {
        let schema = build_schema();
        let gi = schema
            .settings
            .iter()
            .find(|s| s.id == "global_illumination_quality")
            .expect("global illumination in the schema");
        assert!(gi.values.iter().all(|v| v.id != "ultra"));
        for saved in ["ultra", "3"] {
            let taken: Vec<&str> = gi
                .values
                .iter()
                .filter(|v| v.aliases.iter().any(|a| a == saved))
                .map(|v| v.id.as_str())
                .collect();
            assert_eq!(taken, ["high"], "{saved}");
        }
    }

    #[test]
    fn upscaler_mode_schema_lists_native_and_ultra_quality_with_aliases() {
        let schema = build_schema();
        let mode = schema
            .settings
            .iter()
            .find(|s| s.id == "upscaler_mode")
            .expect("upscaler_mode setting present");
        assert_eq!(mode.default_id, "default");
        let ids: Vec<&str> = mode.values.iter().map(|v| v.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "default",
                "native",
                "ultra quality",
                "quality",
                "balanced",
                "performance",
                "ultra performance",
            ]
        );
        let native = mode.values.iter().find(|v| v.id == "native").unwrap();
        assert_eq!(native.value, "dlaa");
        assert_eq!(native.label_key, Some("menu.choice.native"));
        for alias in ["dlaa", "native", "1.0", "1"] {
            assert!(
                native.aliases.iter().any(|a| a.eq_ignore_ascii_case(alias)),
                "native missing alias {alias}: {:?}",
                native.aliases
            );
        }
        let uq = mode.values.iter().find(|v| v.id == "ultra quality").unwrap();
        assert_eq!(uq.value, "ultraquality");
        assert_eq!(uq.label_key, Some("menu.choice.ultra_quality"));
        for alias in ["ultraquality", "ultra_quality", "ultra quality", "ultra-quality", "0.77"] {
            assert!(
                uq.aliases.iter().any(|a| a.eq_ignore_ascii_case(alias)),
                "ultra quality missing alias {alias}: {:?}",
                uq.aliases
            );
        }
    }

    #[test]
    fn schema_read_keys_cover_xiaohu_aliases_for_framegen_framerate_and_fps_pill() {
        let schema = build_schema();
        let read_keys = |id: &str| {
            schema
                .settings
                .iter()
                .find(|s| s.id == id && s.page == "xiaohu")
                .unwrap_or_else(|| panic!("{id} in xiaohu page schema"))
                .read_keys
                .clone()
        };
        let fg = read_keys("frame_generation");
        assert!(fg.iter().any(|k| k == "XIAOHU_FRAMEGEN"), "{fg:?}");
        assert!(fg.iter().any(|k| k == "XIAOHU_FRAMEGEN_X"), "{fg:?}");
        let fps = read_keys("frame_rate");
        assert!(fps.iter().any(|k| k == "XIAOHU_FRAME_INTERVAL_MS"), "{fps:?}");
        let pill = read_keys("fps_pill");
        assert!(pill.iter().any(|k| k == "XIAOHU_FPS_LINE"), "{pill:?}");
    }

    #[test]
    fn frame_warp_exports_as_default_off_live_toggle_writing_both_spellings() {
        let schema = build_schema();
        let fw = schema
            .settings
            .iter()
            .find(|s| s.id == "frame_warp" && s.page == "xiaohu")
            .expect("frame_warp in xiaohu page schema");
        assert_eq!(fw.section.as_deref(), Some("framegen"));
        assert_eq!(fw.kind, "toggle");
        assert_eq!(fw.default_id, "off");
        assert!(!fw.restart_needed);
        assert_eq!(fw.key, "XIAOHU_FRAME_WARP");
        assert_eq!(fw.read_keys, vec!["XIAOHU_FRAME_WARP", "VICTORY_FRAME_WARP"]);
        assert_eq!(fw.values.len(), 2);
        let off = &fw.values[0];
        let on = &fw.values[1];
        assert_eq!(off.id, "off");
        assert_eq!(on.id, "on");
        assert!(off.writes.iter().any(|w| w.key == "XIAOHU_FRAME_WARP" && w.value == "0"));
        assert!(off.writes.iter().any(|w| w.key == "VICTORY_FRAME_WARP" && w.value == "0"));
        assert!(on.writes.iter().any(|w| w.key == "XIAOHU_FRAME_WARP" && w.value == "1"));
        assert!(on.writes.iter().any(|w| w.key == "VICTORY_FRAME_WARP" && w.value == "1"));
        assert!(schema.managed_keys.contains("XIAOHU_FRAME_WARP"));
        assert!(schema.managed_keys.contains("VICTORY_FRAME_WARP"));
    }

    #[test]
    fn dlss_rr_shadows_exports_under_ray_tracing_default_off_restart_only() {
        let schema = build_schema();
        let at = |id: &str| {
            schema
                .settings
                .iter()
                .position(|s| s.id == id && s.page == "xiaohu")
                .unwrap_or_else(|| panic!("{id} in xiaohu page schema"))
        };
        let rt = at("ray_tracing");
        assert_eq!(at("dlss_rr_shadows"), rt + 1);

        let rr = &schema.settings[rt + 1];
        assert_eq!(rr.section.as_deref(), Some("visual"));
        assert_eq!(rr.kind, "toggle");
        assert_eq!(rr.default_id, "off");
        assert!(rr.restart_needed);
        assert_eq!(rr.key, "XIAOHU_DLSS_RR_SHADOWS");
        assert_eq!(
            rr.read_keys,
            vec!["XIAOHU_DLSS_RR_SHADOWS", "VICTORY_DLSS_RR_SHADOWS"]
        );
        assert_eq!(rr.values.len(), 2);
        assert_eq!(rr.values[0].id, "off");
        assert_eq!(rr.values[0].value, "0");
        assert_eq!(rr.values[1].id, "on");
        assert_eq!(rr.values[1].value, "1");
        assert!(schema.managed_keys.contains("XIAOHU_DLSS_RR_SHADOWS"));
    }

    #[test]
    fn the_switch_rows_export_with_their_defaults_and_words() {
        use xiaohu_core::menu_defaults as defaults;
        let schema = build_schema();
        let json = menu_schema_json();
        let at = |id: &str| {
            schema
                .settings
                .iter()
                .position(|s| s.id == id && s.page == "xiaohu")
                .unwrap_or_else(|| panic!("{id} in xiaohu page schema"))
        };
        let rt = at("ray_tracing");
        assert_eq!([at("steady_shadows"), at("reflection_rays"), at("room_light")], [rt + 2, rt + 3, rt + 4]);
        assert_eq!(at("even_frames"), at("frame_generator") + 1);
        for (id, var, alias, section, live, on) in [
            ("steady_shadows", "XIAOHU_GI_FRESH", "VICTORY_GI_FRESH", "visual", true, defaults::GI_FRESH),
            ("reflection_rays", "XIAOHU_REFL_RAYS_HIGH", "VICTORY_REFL_RAYS_HIGH", "visual", false, defaults::REFL_RAYS_HIGH),
            ("room_light", "XIAOHU_AMBIENT_ROOM_NEAR", "VICTORY_AMBIENT_ROOM_NEAR", "visual", false, defaults::AMBIENT_ROOM_NEAR),
            ("even_frames", "XIAOHU_FG_EVEN_SHOW", "VICTORY_FG_EVEN_SHOW", "framegen", true, defaults::FG_EVEN_SHOW),
            ("fg_by_load", "XIAOHU_FG_AUTO", "VICTORY_FG_AUTO", "framegen", true, defaults::FG_BY_LOAD),
            ("adaptive_frame", "XIAOHU_BRAIN", "VICTORY_BRAIN", "framegen", true, defaults::ADAPTIVE_FRAME),
            ("neural_forecast", "XIAOHU_BRAIN_NEURAL", "VICTORY_BRAIN_NEURAL", "framegen", true, defaults::NEURAL_FORECAST),
            ("skip_hidden", "XIAOHU_SKIP_HIDDEN", "VICTORY_SKIP_HIDDEN", "framegen", true, defaults::SKIP_HIDDEN),
            ("tune_pc", "XIAOHU_TUNE", "VICTORY_TUNE", "framegen", true, defaults::TUNE_PC),
            ("steady_fps", "XIAOHU_LOAD_GOVERNOR", "VICTORY_LOAD_GOVERNOR", "framegen", false, defaults::LOAD_GOVERNOR),
            ("fast_detail", "XIAOHU_FAST_DETAIL", "VICTORY_FAST_DETAIL", "framegen", true, defaults::FAST_DETAIL),
            ("road_ahead", "XIAOHU_ROAD_AHEAD", "VICTORY_ROAD_AHEAD", "framegen", false, defaults::ROAD_AHEAD),
            ("console_pace", "XIAOHU_CONSOLE_PACE", "VICTORY_CONSOLE_PACE", "framegen", false, defaults::CONSOLE_PACE),
            ("phone_photos", "XIAOHU_PHONE_PHOTOS", "VICTORY_PHONE_PHOTOS", "display", true, defaults::PHONE_PHOTOS),
            ("fresh_autosave", "XIAOHU_FRESH_AUTOSAVE", "VICTORY_FRESH_AUTOSAVE", "framegen", true, defaults::FRESH_AUTOSAVE),
            ("saved_place", "XIAOHU_SAVED_PLACE", "VICTORY_SAVED_PLACE", "framegen", false, defaults::SAVED_PLACE),
        ] {
            assert!(SWITCH_ROWS.contains(&id), "{id}");
            let s = &schema.settings[at(id)];
            assert_eq!(s.section.as_deref(), Some(section), "{id}");
            assert_eq!(s.key, var);
            assert_eq!(s.read_keys, vec![var, alias]);
            assert_eq!(s.restart_needed, !live, "{id}");
            let words = if id == "reflection_rays" { ["normal", "more"] } else { ["off", "on"] };
            assert_eq!(s.kind, if id == "reflection_rays" { "choice" } else { "toggle" });
            assert_eq!(s.default_id, words[usize::from(on)], "{id}");
            assert_eq!(s.values.len(), 2);
            for (value, (word, (number, said))) in
                s.values.iter().zip(words.into_iter().zip([("0", ["off", "false", "no"]), ("1", ["on", "true", "yes"])]))
            {
                assert_eq!((value.id.as_str(), value.value.as_str()), (word, number));
                assert!(value.label_key.is_some(), "{id} {word} has a translated name");
                for alias in said.into_iter().chain([word, number]) {
                    assert!(value.aliases.iter().any(|a| a == alias), "{id} {word}: {alias}");
                }
                let writes: Vec<_> = value.writes.iter().map(|w| (w.key.as_str(), w.value.as_str())).collect();
                assert_eq!(writes, [(var, number)]);
            }
            assert!(schema.managed_keys.contains(var));
            assert!(all_reset_keys().iter().any(|k| k == alias), "{alias}");
            // What the row says of when it changes.
            let about = &s.about_fallback;
            assert_eq!(about.contains("Changes at once."), live, "{id}");
            assert_eq!(about.contains("Takes effect after a restart."), !live, "{id}");
        }
        for id in UNREAD {
            assert!(!json.contains(&format!("\"id\": \"{id}\"")), "{id} has no row in the launcher");
        }
    }

    #[test]
    fn rows_of_buttons_xbox_controllers_keep_to_themselves_say_so() {
        let schema = build_schema();
        let about = |id: &str| {
            let row = schema.settings.iter().find(|s| s.id == id).expect("the button's row");
            (row.about_key.as_str(), row.about_fallback.contains("Xbox Accessories app"))
        };
        for id in ["bind_guide", "bind_misc", "bind_paddle_r1", "bind_paddle_l1", "bind_paddle_r2", "bind_paddle_l2"] {
            assert_eq!(about(id), ("pad_bind.row.about_not_xbox", true), "{id}");
        }
        for id in ["bind_a", "bind_lt", "bind_view", "bind_create", "bind_touchpad"] {
            assert_eq!(about(id), ("pad_bind.row.about", false), "{id}");
        }
    }

    #[test]
    fn graphics_preset_exports_before_the_performance_preset_restart_only() {
        let schema = build_schema();
        let at = schema.settings.iter().position(|s| s.id == "graphics_preset").expect("graphics_preset in the schema");
        let row = &schema.settings[at];
        assert_eq!(schema.settings[at + 1].id, "performance_preset");
        assert_eq!((row.page, row.section.as_deref()), ("xiaohu", Some("visual")));
        assert_eq!((row.kind, row.default_id.as_str(), row.restart_needed), ("choice", "series_s", true));
        assert_eq!(row.read_keys, vec!["XIAOHU_PRESET_KEY", "VICTORY_PRESET_KEY"]);
        let values: Vec<_> = row.values.iter().map(|v| (v.id.as_str(), v.value.as_str())).collect();
        assert_eq!(values, [("series_s", ""), ("low", "0x7c3f7b63")]);
        assert!(row.about_fallback.contains("Takes effect after a restart."));
    }

    #[test]
    fn mvfg_can_be_chosen_and_says_what_it_is() {
        let schema = build_schema();
        let row = schema.settings.iter().find(|s| s.id == "frame_generator" && s.page == "xiaohu").expect("frame_generator");
        assert!(row.values.iter().any(|v| v.id == "mvfg"));
        assert!(row.about_fallback.contains("MVFG is lighter on the card than DLSS"));
        assert!(!row.restart_needed);
    }

    #[test]
    fn dlss_nr_exports_as_an_off_toggle_that_names_the_players_folder() {
        let schema = build_schema();
        let row = schema
            .settings
            .iter()
            .find(|s| s.id == "dlss_nr" && s.page == "xiaohu")
            .expect("dlss_nr in xiaohu page schema");
        assert_eq!(row.kind, "toggle");
        assert_eq!(row.default_id, "off");
        assert_eq!(row.key, "XIAOHU_DLSS_NR");
        assert!(!row.restart_needed);
        for (id, value) in [("on", "1"), ("off", "0")] {
            let choice = row.values.iter().find(|v| v.id == id).expect(id);
            for key in ["XIAOHU_DLSS_NR", "VICTORY_DLSS_NR"] {
                assert!(choice.writes.iter().any(|w| w.key == key && w.value == value), "{id} {key}");
                assert!(schema.managed_keys.contains(key), "{key}");
            }
        }
        let def = xiaohu_game::settings::SETTINGS.iter().find(|s| s.key == "dlss_nr").expect("the setting");
        assert!(def.about.contains(r"nvidia-sdk\DLSS5") && def.about.contains("616.64"), "{}", def.about);
    }

    #[test]
    fn aniso_16_exports_under_picture_default_off_restart_only() {
        let schema = build_schema();
        let entry = schema
            .settings
            .iter()
            .find(|s| s.id == "aniso_16" && s.page == "xiaohu")
            .expect("aniso_16 in xiaohu page schema");
        assert_eq!(entry.section.as_deref(), Some("visual"));
        assert_eq!(entry.default_id, "off");
        assert!(entry.restart_needed);
        assert_eq!(entry.key, "XIAOHU_ANISO_16");
        assert!(schema.managed_keys.contains("XIAOHU_ANISO_16"));
        assert!(schema.managed_keys.contains("VICTORY_ANISO_16"));
    }

    #[test]
    fn window_mode_exports_three_choices_and_the_old_empty_line_is_a_window() {
        let schema = build_schema();
        let entry = schema
            .settings
            .iter()
            .find(|s| s.id == "display_mode" && s.page == "xiaohu")
            .expect("display_mode in xiaohu page schema");
        assert_eq!(entry.section.as_deref(), Some("display"));
        // No line at all: nobody has chosen.
        assert_eq!(entry.default_id, "automatic");
        assert!(!entry.restart_needed);
        let values: Vec<_> = entry.values.iter().map(|v| (v.id.as_str(), v.value.as_str())).collect();
        assert_eq!(values, [("automatic", "automatic"), ("windowed", "windowed"), ("borderless", "borderless")]);
        for (value, empty) in entry.values.iter().zip([false, true, false]) {
            assert_eq!(value.aliases.iter().any(|a| a.is_empty()), empty, "{}", value.id);
            assert_eq!(value.writes.len(), 1);
            assert_eq!(value.writes[0].key, "XIAOHU_DISPLAY_MODE");
            assert!(value.label_key.is_some());
        }
    }

    #[test]
    fn load_tip_exports_under_framegen_default_short_restart_only() {
        let schema = build_schema();
        let entry = schema
            .settings
            .iter()
            .find(|s| s.id == "load_tip" && s.page == "xiaohu")
            .expect("load_tip in xiaohu page schema");
        assert_eq!(entry.section.as_deref(), Some("framegen"));
        assert_eq!(entry.kind, "choice");
        assert_eq!(entry.default_id, "short");
        assert!(entry.restart_needed);
        assert_eq!(entry.read_keys, vec!["XIAOHU_LOAD_TIP", "VICTORY_LOAD_TIP"]);
        let values: Vec<_> = entry.values.iter().map(|v| (v.id.as_str(), v.value.as_str(), v.label_key)).collect();
        assert_eq!(
            values,
            [("short", "", Some("menu.choice.short")), ("keep", "keep", Some("menu.choice.full_length"))]
        );
        assert!(schema.managed_keys.contains("XIAOHU_LOAD_TIP"));
    }

    #[test]
    fn skip_intro_exports_under_framegen_default_auto_restart_only() {
        let schema = build_schema();
        let entry = schema
            .settings
            .iter()
            .find(|s| s.id == "skip_intro" && s.page == "xiaohu")
            .expect("skip_intro in xiaohu page schema");
        assert_eq!(entry.section.as_deref(), Some("framegen"));
        assert_eq!(entry.kind, "choice");
        assert_eq!(entry.default_id, "auto");
        assert!(entry.restart_needed);
        assert_eq!(entry.key, "XIAOHU_SKIP_INTRO");
        assert_eq!(entry.read_keys, vec!["XIAOHU_SKIP_INTRO", "VICTORY_SKIP_INTRO"]);
        let ids: Vec<&str> = entry.values.iter().map(|v| v.id.as_str()).collect();
        assert_eq!(ids, ["auto", "on", "off"]);
        assert_eq!(entry.values[0].value, "");
        assert_eq!(entry.values[1].value, "on");
        assert_eq!(entry.values[2].value, "off");
        assert!(entry.values[0].aliases.iter().any(|a| a == "default"));
        assert!(entry.values[1].aliases.iter().any(|a| a == "1"));
        assert!(entry.values[2].aliases.iter().any(|a| a == "0"));
        assert!(schema.managed_keys.contains("XIAOHU_SKIP_INTRO"));
    }

    #[test]
    fn every_env_backed_setting_maps_to_a_loaded_victory_key() {
        let schema = build_schema();
        for opt in SETTINGS.iter().filter(|s| s.env.is_some()) {
            let vkey = victory_key_for_opt(opt.key);
            assert!(
                !vkey.starts_with("XIAOHU_SETTING_"),
                "env-backed setting {} fell through to unread key {vkey}",
                opt.key
            );
        }
        let shadow = schema
            .settings
            .iter()
            .find(|s| s.id == "shadow_sharpness")
            .expect("shadow_sharpness in schema");
        assert_eq!(shadow.key, "XIAOHU_SHADOW_SHARPNESS");
        assert_eq!(
            shadow.read_keys,
            vec!["XIAOHU_SHADOW_SHARPNESS", "VICTORY_SHADOW_SHARPNESS"]
        );
        assert!(schema.managed_keys.contains("XIAOHU_SHADOW_SHARPNESS"));
    }

    /// The launcher writes what the bindings read, and shows what the menu wrote.
    #[test]
    fn the_controllers_buttons_are_a_row_each_that_the_bindings_read() {
        let schema = build_schema();
        let rows: Vec<&SettingSpec> =
            schema.settings.iter().filter(|s| s.section.as_deref() == Some("pad_buttons")).collect();
        assert_eq!(rows.len(), bindings::BUTTON_COUNT);
        for (row, def) in rows.iter().zip(&bindings::BUTTONS) {
            assert_eq!((row.id, row.page, row.key.as_str()), (def.row, "controller", def.var));
            assert_eq!(row.default_id, "default");
            assert!(schema.managed_keys.contains(def.var), "{}", def.var);
            assert_eq!(row.values.len(), bindings::menu_action_choices().len());
            for (value, &action) in row.values.iter().zip(bindings::menu_action_choices()) {
                assert_eq!(value.writes.len(), 1);
                assert_eq!(value.writes[0].key, def.var);
                assert_eq!(TargetAction::parse(&value.writes[0].value), Some(action), "{}", value.id);
                assert_eq!(value.id, action.to_ini_value());
            }
        }
        let reset = all_reset_keys();
        assert!(reset.iter().any(|k| k == "VICTORY_DS5_LIGHTBAR"));
        // The buttons, sticks, dead zones and vibration are the player's own work: a reset leaves them.
        for key in ["XIAOHU_PAD_BIND_A", "VICTORY_PAD_BIND_A", "XIAOHU_PAD_LEFT_DEADZONE", "XIAOHU_PAD_VIBRATION"] {
            assert!(!reset.iter().any(|k| k == key), "{key}");
        }
    }

    #[test]
    fn mnk_mode_and_ds5_icons_match_runtime_defaults_and_explicit_off() {
        let schema = build_schema();
        let mnk = schema
            .settings
            .iter()
            .find(|s| s.id == "mnk_mode" && s.page == "xiaohu")
            .expect("mnk_mode in schema");
        assert_eq!(mnk.default_id, "on");
        assert!(mnk.read_keys.iter().any(|k| k == "XIAOHU_CONTROLS"));

        let ds_icons = schema
            .settings
            .iter()
            .find(|s| s.id == "ds5_icons" && s.page == "controller")
            .expect("ds5_icons in schema");
        assert_eq!(ds_icons.default_id, "auto");
        let off = ds_icons.values.iter().find(|v| v.id == "off").unwrap();
        let auto = ds_icons.values.iter().find(|v| v.id == "auto").unwrap();
        assert_eq!(off.value, "0");
        assert_eq!(auto.value, "");
        assert!(ds_icons.read_keys.iter().any(|k| k == "XIAOHU_PROMPTS"));
        assert!(ds_icons.read_keys.iter().any(|k| k == "VICTORY_DUALSENSE_ICONS"));

        let reset_keys = all_reset_keys();
        for expected in [
            "XIAOHU_SHARPENING",
            "VICTORY_SHADOW_SHARPNESS",
            "VICTORY_HDR",
            "VICTORY_HDR_MAX_NITS",
            "VICTORY_HDR_PAPER_WHITE",
            "XIAOHU_TEARING",
            "XIAOHU_UPSCALER",
        ] {
            assert!(
                reset_keys.iter().any(|k| k == expected),
                "all_reset_keys missing {expected}"
            );
        }
        for kept in ["XIAOHU_CONTROLS_INI", "VICTORY_MNK_BINDINGS", "XIAOHU_FRAME_INTERVAL_US", "XIAOHU_CARD_TIMES"] {
            assert!(
                !reset_keys.iter().any(|k| k == kept),
                "a reset must leave the hand-written {kept}"
            );
        }
    }
}
