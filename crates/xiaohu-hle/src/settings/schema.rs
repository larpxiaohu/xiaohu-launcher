//! JSON schema export of the F1 settings menu for the Xiaohu Launcher.
//!
//! Built directly from the same Rust tables the in-game F1 overlay uses
//! (`menu::PAGE0_LAYOUT`, `xiaohu_game::settings::SETTINGS`, `super::EXTRAS`,
//! and `super::victory_writes_for_opt`) so the launcher and F1 menu cannot
//! drift apart.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use xiaohu_game::settings::{Page, SETTINGS, Setting, Target, When};

use super::file::victory_txt;
use super::menu::{PAGE0_LAYOUT, Page0Item, opt_offered, section_fallback};
use super::{
    EXTRAS, ExtraDef, choice_label_key, extra_choice_label_key, title_case_choice,
    victory_env_alias, victory_key_for_opt, victory_writes_for_opt,
};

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
    values: Vec<ValueSpec>,
}

struct MenuSchema {
    pages: Vec<PageSpec>,
    sections: Vec<SectionSpec>,
    settings: Vec<SettingSpec>,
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

fn extra_read_keys(def: &ExtraDef) -> Vec<String> {
    let mut keys = vec![def.victory_var.to_owned()];
    if let Some(x) = def.xiaohu_var {
        push_unique_str(&mut keys, x);
    }
    match def.key {
        "fps_pill" => push_unique_str(&mut keys, "XIAOHU_FPS_LINE"),
        "perf_panel" => push_unique_str(&mut keys, "VICTORY_PERF_OVERLAY"),
        "mnk_preset" => push_unique_str(&mut keys, "VICTORY_MNK_PRESET"),
        "hdr" => push_unique_str(&mut keys, "VICTORY_HDR"),
        "hdr_peak" => push_unique_str(&mut keys, "VICTORY_HDR_MAX_NITS"),
        "hdr_paper_white" => push_unique_str(&mut keys, "VICTORY_HDR_PAPER_WHITE"),
        _ => {}
    }
    keys
}

fn opt_choice_aliases(def: &Setting, choice_text: &str, primary_val: &str) -> Vec<String> {
    let mut aliases = Vec::new();
    push_unique_str(&mut aliases, primary_val);
    push_unique_str(&mut aliases, choice_text);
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
        "first_person" | "nvapi_cvv" | "aniso_16" | "antilag2" | "frame_warp" | "vsync" | "mfg_unlocker" => match choice_text {
            "off" => {
                for a in ["0", "false", "no"] {
                    push_unique_str(&mut aliases, a);
                }
                if matches!(def.key, "vsync" | "mfg_unlocker" | "frame_warp" | "aniso_16") {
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

    let is_toggle_opt = matches!(def.key, "antilag2" | "frame_warp" | "vsync" | "mfg_unlocker" | "aniso_16");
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

    for choice in def.choices {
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
            Some("look.display.windowed" | "look.display.borderless") => disp.to_owned(),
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
        if def.key == "mnk_preset" && ini_val == "suggested" {
            // `default` used to mean Modern PC; it now names the default
            // preset (Suggested). Modern PC has its own value, `modern`.
            push_unique_str(&mut aliases, "default");
        }
        if def.key == "hdr_paper_white" && ini_val == "default" {
            push_unique_str(&mut aliases, "150");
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
        if def.is_toggle {
            if ini_val == "off" {
                for a in ["0", "false", "no"] {
                    push_unique_str(&mut aliases, a);
                }
            } else if ini_val == "on" {
                for a in ["1", "true", "yes"] {
                    push_unique_str(&mut aliases, a);
                }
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
        values,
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

    // Page 0 (Xiaohu curated): walk `menu::PAGE0_LAYOUT` directly.
    let mut cur_section: Option<&'static str> = None;
    for &item in PAGE0_LAYOUT {
        match item {
            Page0Item::Section(sec_key) => {
                cur_section = Some(sec_key);
            }
            Page0Item::Opt(key) if !opt_offered(key) => {}
            Page0Item::Opt(key) => {
                if let Some(def) = SETTINGS.iter().find(|s| s.key == key) {
                    if let Some(sec_key) = cur_section
                        && !sections.iter().any(|s| s.label_key == sec_key)
                    {
                        sections.push(SectionSpec {
                            id: section_id_from_key(sec_key),
                            page: "xiaohu",
                            label_key: sec_key,
                            label_fallback: section_fallback(sec_key).to_owned(),
                        });
                    }
                    settings.push(build_opt_spec(def, "xiaohu", cur_section));
                }
            }
            Page0Item::Extra(key) => {
                if let Some(def) = EXTRAS.iter().find(|e| e.key == key) {
                    if let Some(sec_key) = cur_section
                        && !sections.iter().any(|s| s.label_key == sec_key)
                    {
                        sections.push(SectionSpec {
                            id: section_id_from_key(sec_key),
                            page: "xiaohu",
                            label_key: sec_key,
                            label_fallback: section_fallback(sec_key).to_owned(),
                        });
                    }
                    settings.push(build_extra_spec(def, "xiaohu", cur_section));
                }
            }
            Page0Item::Action(_) => {}
        }
    }

    // Page 1 (Picture): exact same filter & order as `menu::entries_for_page(s, 1)`.
    for def in SETTINGS.iter().filter(|s| s.page == Page::Picture && opt_offered(s.key)) {
        settings.push(build_opt_spec(def, "picture", None));
    }

    // Page 2 (Untested): exact same filter & order as `menu::entries_for_page(s, 2)`.
    for def in SETTINGS.iter().filter(|s| s.page == Page::Untested) {
        settings.push(build_opt_spec(def, "untested", None));
    }

    let mut managed_keys = BTreeSet::new();
    for s in &settings {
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

/// Serializes the F1 settings menu definition to JSON for `victory.exe settings-schema`.
pub fn menu_schema_json() -> String {
    let schema = build_schema();
    let mut out = String::with_capacity(64 * 1024);
    out.push_str("{\n");
    out.push_str("  \"version\": 1,\n");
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

        let page_ids = ["xiaohu", "picture", "untested"];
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
            assert!(
                schema.settings.iter().any(|s| s.id == opt.key),
                "SETTINGS {} missing from schema",
                opt.key
            );
            let k = victory_key_for_opt(opt.key);
            assert!(
                schema.managed_keys.contains(&k),
                "SETTINGS key {k} missing from managed_keys"
            );
        }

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
}
