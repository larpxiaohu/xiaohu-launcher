//! "My profiles" (F1 > Picture > My profiles, or T > My profiles): the picture and performance rows as they stand, kept under a name of the player's own.
//!
//! They are the slots the tools had already (`GraphicsProfiles\profile-N.ini` beside `settings.ini`, the name as `profile_name_N` in the menu's file), read
//! and written by `super::share`. The benchmark keeps its results in the first six of them. What a profile holds is said here, whatever else its file has:
//! no key, no language, no folder, no sound, no window, no save. Loading one goes the way a click on each row goes, so the tools' Undo takes it back as one step.

use std::path::Path;

use super::base::game::settings::{Page, SETTINGS, When, renamed_key};
use super::base::{begin, ours, ready};
use super::look::{self, Item, studio};
use super::share::{self, Entry, Line, MENU_SECTION, MenuSet};
use super::{State, extra, i18n, lighting, menu, neural, picture};

/// So many there can be.
pub(super) const MOST: usize = 10;
/// The benchmark's results go into the first of them alone, so a new profile takes the others first.
const OF_THE_BENCHMARK: usize = 6;
/// A larger file is no profile.
const MAX_BYTES: u64 = 256 * 1024;
/// A name has at most so many letters.
const NAME_MOST: usize = 32;

/// The options of the settings' file that a profile holds, besides all of the page "untested" (the game's own quality settings).
const OPTIONS: &[&str] = &[
    "resolution", "frame_rate", "upscaler", "upscaler_mode", "upscaler_sharpening", "scaling_mode", "taa", "reflex", "frame_warp", "frame_warp_reach", "sync_interval",
    "frame_generation", "frame_generator", "stay_under_screen", "quicker_controls", "neural_forecast",
    "texture_detail", "sharper_textures", "draw_distance", "car_detail_distance", "crowd_density", "traffic_density",
    "motion_blur", "motion_blur_limit", "motion_blur_scale", "exposure", "color_temperature", "gamma",
];

/// The rows of `extra::STARTS` that a profile holds. The console is with them.
const ROWS: &[&str] = &[
    "picture_preset", "fps60", "extra_fps", "optimised", "reflex_own_lead", "second_queue", "texture_nearest", "texture_near", "sharp_at_speed", "far_detail",
    "shorter_waits",
    "aspect_ratio", "ultrawide", "ultrawide_scale", "supersampling", "stretch", "pause_bars", "cutscene_bars",
    "faster_rays", "leaner_objects", "fine_hair",
    "dlss_preset", "sharpener", "mip_bias", "aniso", "hdr", "hdr_paper_white", "hdr_max_nits", "tearing", "pace",
    "ray_tracing", "rt_faster", "ray_reconstruction", "rr_preset", "rr_raw", "water_filter", "hw_rt_host", "hw_rt_positions", "hw_rt_compact", "crisp_shadows", "far_car_shadows", "distant_rt_shadows",
    "vignette", "aim_vignette", "darkening_strength", "screen_gradient", "screen_overlay", "film_grain", "lens_flare", "depth_of_field", "heat_haze", "fog_filter", "deband", "weather",
    "light_estimate", "shadow_lift", "picture_grade", "picture_contrast", "picture_saturation", "picture_highlights", "picture_shadows", "neutral_probe", "reflection_estimate", "fog_cap", "water_light", "leave_out", "repainted_textures", "chroma_scrub", "mirror_light",
    "fg_backend", "fg_keep_full", "fg_room", "fsr4_int8", "cutscene_gate", "movie_gate",
];
const CONSOLE: &str = "console";

/// The rows of DLSS 5 have a section of their own.
const DLSS5_SECTION: &str = "dlss5";

const HEAD: &str = "; Xiaohu Native: one of \"My profiles\" (F1 > Picture > My profiles), picture and performance settings alone.\n\
                    ; Its name is in menu_style.ini (profile_name_N). A setting this version does not know is passed over and stays in here.\n\n";

fn option(key: &str) -> Option<usize> {
    let key = renamed_key(key).unwrap_or(key);
    SETTINGS.iter().position(|def| def.key == key)
}

fn neural_row(key: &str) -> Option<&'static str> {
    neural::rows().find(|row| *row == key)
}

/// Whether a profile holds this row.
fn holds(section: &str, key: &str) -> bool {
    match section {
        share::SETTINGS_SECTION => option(key).is_some_and(|i| SETTINGS[i].page == Page::Untested || OPTIONS.contains(&SETTINGS[i].key)),
        MENU_SECTION => key == CONSOLE || ROWS.contains(&key),
        DLSS5_SECTION => neural_row(key).is_some(),
        _ => false,
    }
}

/// A row of another version: this one has none of that name.
fn is_unknown(line: &Line) -> bool {
    match line.section.as_str() {
        share::SETTINGS_SECTION => option(&line.key).is_none() && !ours::has_row(&line.key),
        MENU_SECTION => extra::start(&line.key).is_none() && !matches!(line.key.as_str(), CONSOLE | "see" | "text" | "style"),
        DLSS5_SECTION => neural_row(&line.key).is_none(),
        _ => false,
    }
}

/// The lines of a profile's file, or why it is none.
fn read(path: &Path) -> Result<Vec<Line>, String> {
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if size > MAX_BYTES {
        return Err(i18n::format("look.keybinds.err.too_big", &[&(MAX_BYTES / 1024)]));
    }
    let text = super::read_text(path).map_err(|e| e.to_string())?;
    let mut lines = share::parse(&text)?;
    for line in &mut lines {
        // (The benchmark names it so.)
        if line.section == share::SETTINGS_SECTION && line.key == "neural_rendering" {
            (line.section, line.key) = (DLSS5_SECTION.into(), "enabled".into());
        }
    }
    if !lines.iter().any(|line| holds(&line.section, &line.key)) {
        return Err(i18n::text("look.mine.empty").to_owned());
    }
    share::without_old_reflex(&text, &mut lines);
    Ok(lines)
}

/// The text of a profile of what counts now, and how many rows are in it. `others`: rows of another version, which stay in it.
fn render(s: &State, others: &[Line]) -> (String, usize) {
    let mut all = share::snapshot(s);
    // (Where a variable says what such a row is, it shows that and not the player's own choice.)
    all.retain(|e| holds(e.section, &e.key) && !(e.section == MENU_SECTION && ours::fixed(&e.key)));
    if !all.iter().any(|e| e.section == MENU_SECTION && e.key == CONSOLE) {
        let value = if menu::series_s(s) { "series-s" } else { "series-x" };
        all.push(Entry { section: MENU_SECTION, key: CONSOLE.into(), value: value.into() });
    }
    let dlss5 = neural::rows().map(|key| {
        let row = neural::row(key);
        (key.to_owned(), row.values[row.at].clone())
    });
    let mut dlss5: Vec<(String, String)> = dlss5.collect();
    let count = all.len() + dlss5.len();
    for section in [share::SETTINGS_SECTION, MENU_SECTION] {
        all.extend(others.iter().filter(|line| line.section == section).map(|line| Entry { section, key: line.key.clone(), value: line.value.clone() }));
    }
    dlss5.extend(others.iter().filter(|line| line.section == DLSS5_SECTION).map(|line| (line.key.clone(), line.value.clone())));
    let dlss5: String = dlss5.iter().map(|(key, value)| format!("{key} = {value}\n")).collect();
    // (The words at the head of an export are not for this.)
    let text = share::render(&all);
    let from = text.find('[').unwrap_or(0);
    (format!("{}{HEAD}{}\n[{DLSS5_SECTION}]\n{dlss5}", share::REFLEX_SINCE, &text[from..]), count)
}

/// What loading a profile did.
#[derive(Default, Debug)]
pub(super) struct Loaded {
    pub(super) changed: usize,
    /// Changed, and counting from the next start on.
    pub(super) next: Vec<Item>,
    /// "60 fps" says what they are in this run, so they could not be changed.
    pub(super) held: Vec<Item>,
    /// Left as they were: this version or this PC does not have that value, or something outside says it.
    pub(super) left: Vec<Item>,
    /// Rows of another version.
    pub(super) unknown: usize,
}

/// What a row is now, as the tools' Undo counts it.
fn at(s: &State, item: Item) -> usize {
    match item {
        Item::Opt(i) => menu::index(s.opts[i].wanted),
        Item::Start(i) => extra::current(s, i),
        Item::Neural(key) => neural::row(key).at,
        Item::Console => usize::from(menu::series_s(s)),
        _ => 0,
    }
}

/// Whether something else than the player says what a row is; `Some(true)`: "60 fps" does.
fn fixed(s: &State, item: Item) -> Option<bool> {
    match item {
        Item::Opt(i) => s.opts[i].env.is_some().then(|| s.opts[i].def.env.is_some_and(begin::of_sixty)),
        Item::Start(i) => extra::fixed(i).then(|| extra::STARTS[i].first.is_some_and(begin::of_sixty)),
        Item::Console => menu::console_fixed().then_some(false),
        _ => None,
    }
}

/// Whether the player could click the row to this value here.
fn offered(s: &State, item: Item, to: usize) -> bool {
    match item {
        // (Every percent of it is on its bar, though the list has the modes alone.)
        Item::Opt(i) if super::render_scale::is(s.opts[i].def) => s.opts[i].ready,
        Item::Opt(i) => s.opts[i].ready && look::opt_picks(&s.opts[i], crate::render::generate::xess_offered().is_ok()).contains(&menu::pick(to)),
        Item::Start(i) => ready::start(extra::STARTS[i].key),
        _ => true,
    }
}

/// Whether a change of the row counts from the next start on.
fn waits(s: &State, item: Item) -> bool {
    match item {
        Item::Opt(i) => matches!(s.opts[i].when(s.live), When::Start(_)),
        Item::Start(i) => {
            let key = extra::STARTS[i].key;
            ours::waits(key).unwrap_or_else(|| !(picture::live(key) || lighting::live(key) || extra::live_row(key)))
        }
        Item::Console => true,
        _ => false,
    }
}

/// As a click on the row does it.
fn click(s: &mut State, item: Item, to: usize) {
    match item {
        Item::Opt(i) => menu::change(s, i, menu::pick(to)),
        Item::Start(i) => {
            extra::set(s, i, to);
            picture::after_set(extra::STARTS[i].key, extra::STARTS[i].values[to].0);
        }
        Item::Neural(key) => {
            if let Err(why) = neural::set(&s.path, key, Some(to)) {
                tracing::warn!("menu: {key}: {why}");
            }
        }
        Item::Console => menu::switch_console(s),
        _ => {}
    }
}

/// Reads a profile and gives every row in it that is another now the profile's value. An error: it cannot be read, and nothing was changed.
pub(super) fn load(s: &mut State, path: &Path) -> Result<Loaded, String> {
    let lines = read(path)?;
    let mut said = Loaded { unknown: lines.iter().filter(|line| is_unknown(line)).count(), ..Loaded::default() };
    let (dlss5, rows): (Vec<Line>, Vec<Line>) = lines.into_iter().filter(|line| holds(&line.section, &line.key)).partition(|line| line.section == DLSS5_SECTION);
    let plan = share::plan(&rows);
    for (name, why) in &plan.skipped {
        tracing::info!("menu: profile: {name}: {why}");
        said.left.extend(named(name));
    }
    let mut wants: Vec<(Item, usize)> = plan.settings.iter().map(|&(i, pick)| (Item::Opt(i), menu::index(pick))).collect();
    for set in &plan.menu {
        if let MenuSet::Console { series_s } = set {
            wants.push((Item::Console, usize::from(*series_s)));
        }
    }
    wants.extend(plan.starts.iter().map(|&(i, to)| (Item::Start(i), to)));
    for key in neural::rows() {
        let Some(line) = dlss5.iter().rev().find(|line| line.key == key) else { continue };
        match neural::row(key).values.iter().position(|value| value.eq_ignore_ascii_case(&line.value)) {
            Some(to) => wants.push((Item::Neural(key), to)),
            None => said.left.push(Item::Neural(key)),
        }
    }
    // Only what is another now: every row of it is written into its file.
    wants.retain(|&(item, to)| {
        if at(s, item) == to {
            return false;
        }
        match fixed(s, item) {
            Some(true) => said.held.push(item),
            Some(false) => said.left.push(item),
            None if !offered(s, item, to) => said.left.push(item),
            None => return true,
        }
        false
    });
    picture::set_pending(None);
    for &(item, to) in &wants {
        click(s, item, to);
    }
    super::renew(s);
    for (item, to) in wants {
        if at(s, item) != to {
            said.left.push(item);
            continue;
        }
        said.changed += 1;
        if waits(s, item) {
            said.next.push(item);
        }
    }
    tracing::info!(
        "menu: profile {} loaded: {} rows changed, {} of them from the next start on, {} held by 60 fps, {} left as they were, {} unknown",
        path.display(),
        said.changed,
        said.next.len(),
        said.held.len(),
        said.left.len(),
        said.unknown
    );
    Ok(said)
}

/// The row that `share::plan` names so.
fn named(name: &str) -> Option<Item> {
    match name.split_once('.')? {
        (MENU_SECTION, CONSOLE) => Some(Item::Console),
        (MENU_SECTION, key) => extra::start(key).map(Item::Start),
        (_, key) => option(key).map(Item::Opt),
    }
}

// ---------------------------------------------------------------- the profiles there are

/// The slots that have a profile. (Nothing in them is read for that.)
pub(super) fn there(s: &State) -> Vec<usize> {
    (0..MOST).filter(|&n| studio::slot(s, n).is_file()).collect()
}

fn name_key(n: usize) -> String {
    format!("profile_name_{n}")
}

pub(super) fn name(s: &State, n: usize) -> String {
    menu::value(s, &name_key(n)).unwrap_or_else(|| i18n::format("look.mine.auto_name", &[&(n + 1)]))
}

/// A name as it is kept: one line, any letters. Nothing: there is none in it. It is never the name of a file.
pub(super) fn clean(raw: &str) -> Option<String> {
    // (Marks that turn the direction of writing, and the one at the head of a file, are not seen.)
    let unseen = |c: char| matches!(c, '\u{feff}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let seen: String = raw.chars().filter(|&c| !unseen(c)).map(|c| if c.is_control() { ' ' } else { c }).collect();
    let words = seen.split_whitespace().collect::<Vec<_>>().join(" ");
    let name: String = words.chars().take(NAME_MOST).collect();
    let name = name.trim_end().to_owned();
    (!name.is_empty()).then_some(name)
}

/// Keeps what counts now as a new profile with the next free name: its slot, and how many rows are in it.
pub(super) fn save_new(s: &mut State) -> Result<(usize, usize), String> {
    let there = there(s);
    let free = (OF_THE_BENCHMARK..MOST).chain(0..OF_THE_BENCHMARK).find(|n| !there.contains(n));
    let Some(n) = free else { return Err(i18n::format("look.mine.full", &[&MOST])) };
    let taken: Vec<String> = there.iter().map(|&n| name(s, n)).collect();
    let name = (1..=MOST + 1).map(|i| i18n::format("look.mine.auto_name", &[&i])).find(|name| !taken.contains(name)).unwrap_or_default();
    let (text, rows) = render(s, &[]);
    super::save(&studio::slot(s, n), &text).map_err(|e| i18n::format("look.mine.not_saved", &[&e]))?;
    menu::set_value(s, &name_key(n), Some(&name));
    Ok((n, rows))
}

/// Puts what counts now in the place of what the profile has. Rows of another version stay in it, and so do those that something outside says now.
/// The file of 4.1.2 (and the benchmark's) has keys and the controller, too, which no profile holds: it stays beside the new one, as it was, once.
pub(super) fn overwrite(s: &State, n: usize) -> Result<usize, String> {
    let path = studio::slot(s, n);
    let mut others = read(&path).unwrap_or_default();
    let old = path.with_extension("before.ini");
    if others.iter().any(|line| matches!(line.section.as_str(), "controls" | "controller")) && !old.exists() {
        std::fs::copy(&path, &old).map_err(|e| i18n::format("look.mine.not_saved", &[&e]))?;
        tracing::info!("menu: profile: {} had keys, too, and stays as {} (My profiles > Import settings takes it)", path.display(), old.display());
    }
    others.retain(|line| is_unknown(line) || line.section == MENU_SECTION && holds(&line.section, &line.key) && ours::fixed(&line.key));
    let (text, rows) = render(s, &others);
    super::save(&path, &text).map_err(|e| i18n::format("look.mine.not_saved", &[&e]))?;
    Ok(rows)
}

/// Gives the profile another name; `false`: there is no letter in it.
pub(super) fn rename(s: &mut State, n: usize, to: &str) -> bool {
    let Some(name) = clean(to) else { return false };
    menu::set_value(s, &name_key(n), Some(&name));
    true
}

pub(super) fn delete(s: &mut State, n: usize) -> Result<(), String> {
    match std::fs::remove_file(studio::slot(s, n)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(i18n::format("look.mine.not_deleted", &[&e])),
        _ => {}
    }
    menu::set_value(s, &name_key(n), None);
    Ok(())
}

/// (Part of the menu's one test, `the_menu_opens_changes_what_it_shows_and_closes`: the menu is open, in English. `crowd`: an option with two choices or more.)
#[cfg(test)]
pub(super) fn checks(crowd: usize) {
    use super::menu::{BACK, CONFIRM, DOWN, input_with_state};
    use super::state;

    // (The state is locked for one of these at a time.)
    fn with<T>(f: impl FnOnce(&mut State) -> T) -> T {
        f(state().as_mut().unwrap())
    }
    let press = |what| {
        input_with_state(what, 0, &[]);
        input_with_state(0, 0, &[]);
    };
    let file = |n| with(|s| studio::slot(s, n));
    let load_it = |n| {
        let path = file(n);
        with(|s| load(s, &path))
    };
    let slots = || with(|s| there(s));
    let wanted = || with(|s| s.opts[crowd].wanted);
    let choose = |to| {
        with(|s| {
            menu::change(s, crowd, to);
            studio::remember(s);
        })
    };
    let note = || with(|s| s.menu.note.clone()).unwrap_or_default();
    let inverted = super::base::modules::gameinput::mouse::look_invert_y;
    let def = &SETTINGS[crowd];
    let [low, high] = [Some(0), Some(1)];
    let before = wanted();
    assert!(slots().is_empty());

    // Save as new: the first line of the page. It has a name by itself, and nothing that is no picture is in it.
    choose(low);
    with(|s| studio::my_profiles(s));
    press(CONFIRM);
    let n = OF_THE_BENCHMARK;
    assert_eq!(slots(), [n], "{}", note());
    assert_eq!(with(|s| name(s, n)), i18n::format("look.mine.auto_name", &[&1]));
    let text = std::fs::read_to_string(file(n)).unwrap();
    let row = format!("{} = {}\n", def.key, def.choices[0].text);
    assert!(text.contains(&row) && text.contains("\nvignette = ") && text.contains("\nconsole = series-") && text.contains("[dlss5]\nenabled = "), "{text}");
    for word in ["[controls]", "[controller]", "language =", "first_person", "display_mode", "monitor", "adapter", "dsp_gain", "stream_budget"] {
        assert!(!text.contains(word), "{word}: {text}");
    }
    // Loaded at once it changes nothing.
    let same = load_it(n).unwrap();
    assert!(same.changed == 0 && same.left.is_empty() && same.held.is_empty() && same.unknown == 0, "{same:?}");

    // The cursor is on it. Its page: Load, and Undo below that.
    choose(high);
    press(CONFIRM);
    press(CONFIRM);
    assert_eq!(wanted(), low, "{}", note());
    press(DOWN);
    press(CONFIRM);
    assert_eq!(wanted(), high, "{}", note());
    // Overwrite asks first.
    press(DOWN);
    press(CONFIRM);
    assert_eq!(std::fs::read_to_string(file(n)).unwrap(), text);
    press(CONFIRM);
    assert!(!std::fs::read_to_string(file(n)).unwrap().contains(&row));

    // A row of another version is passed over, and stays in the file.
    std::fs::write(file(n), format!("{text}\n[settings]\nrow_of_tomorrow = 7\n[menu]\nother_of_tomorrow = x\n")).unwrap();
    let other = load_it(n).unwrap();
    assert_eq!((other.unknown, other.changed, wanted()), (2, 1, low), "{other:?}");
    with(|s| overwrite(s, n)).unwrap();
    let kept = std::fs::read_to_string(file(n)).unwrap();
    assert!(kept.contains("\nrow_of_tomorrow = 7\n") && kept.contains("\nother_of_tomorrow = x\n") && kept.contains(&row), "{kept}");
    // One of 4.1.2 has keys, too: it stays beside the new one as it was, and is not written over by the next.
    let old = file(n).with_extension("before.ini");
    assert!(!old.exists(), "the ones above had no keys");
    let with_keys = format!("{text}\n[controls]\ninvert_y = 1\n");
    std::fs::write(file(n), &with_keys).unwrap();
    for _ in 0..2 {
        with(|s| overwrite(s, n)).unwrap();
        assert!(!std::fs::read_to_string(file(n)).unwrap().contains("[controls]"));
        assert_eq!(std::fs::read_to_string(&old).unwrap(), with_keys);
    }
    assert_eq!(slots(), [n], "it is no profile of the list");
    // A value there is not: the row stays as it is, and is named. Keys in such a file are not taken.
    let invert = inverted();
    let odd = text.replace(&row, &format!("{} = plenty\n", def.key));
    std::fs::write(file(n), format!("{odd}\n[controls]\ninvert_y = {}\n", u8::from(!invert))).unwrap();
    choose(high);
    let bad = load_it(n).unwrap();
    assert_eq!((bad.left, bad.changed, wanted()), (vec![Item::Opt(crowd)], 0, high));
    assert_eq!(inverted(), invert);
    // A broken file is still there, and changes nothing.
    for broken in ["", "\0\u{1} = [", "[xiaohu-native-settings]\nversion = 1\n", "[xiaohu-native-settings]\nversion = 99\n[settings]\ntaa = off\n"] {
        std::fs::write(file(n), broken).unwrap();
        assert!(load_it(n).is_err(), "{broken:?}");
        assert_eq!((slots(), wanted()), (vec![n], high));
    }

    // Any letters are a name, and it is no file's.
    let odd = "夜晚 = 画质; ..\\a";
    assert!(with(|s| rename(s, n, &format!(" {odd}\n"))) && !with(|s| rename(s, n, " \n ")));
    assert_eq!(with(|s| name(s, n)), odd);
    assert_eq!(with(|s| super::menu_values(&s.path)).remove(&name_key(n)).as_deref(), Some(odd));
    assert_eq!(slots(), [n]);
    // Ten there can be, each with a name of its own.
    while slots().len() < MOST {
        with(save_new).unwrap();
    }
    assert!(with(save_new).is_err());
    let names: std::collections::BTreeSet<String> = (0..MOST).map(|n| with(|s| name(s, n))).collect();
    assert_eq!(names.len(), MOST);
    for n in 0..MOST {
        with(|s| delete(s, n)).unwrap();
    }
    assert!(slots().is_empty() && !with(|s| super::menu_values(&s.path)).keys().any(|key| key.starts_with("profile_name_")));
    choose(before);
    press(BACK);
    press(BACK);
    assert!(!with(|s| studio::active(s)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_profile_of_before_does_not_turn_reflex_on() {
        let reflex = |text: &str| {
            let mut lines = share::parse(text).unwrap();
            share::without_old_reflex(text, &mut lines);
            assert!(lines.iter().any(|line| line.key == "taa"), "the others stay");
            lines.iter().find(|line| line.key == "reflex").map(|line| line.value.clone())
        };
        let of = |value: &str| share::render(&[("taa", "off"), ("reflex", value)].map(|(key, value)| Entry { section: share::SETTINGS_SECTION, key: key.into(), value: value.into() }));
        for value in ["on", "boost", "default"] {
            assert_eq!(reflex(&of(value).replace(share::REFLEX_SINCE, "")), None, "{value}");
            assert_eq!(reflex(&of(value)).as_deref(), Some(value), "saved since then");
        }
        assert_eq!(reflex(&of("off").replace(share::REFLEX_SINCE, "")).as_deref(), Some("off"));
    }

    #[test]
    fn every_row_of_a_profile_is_a_row_of_the_menu() {
        for key in OPTIONS {
            assert!(SETTINGS.iter().any(|def| def.key == *key), "{key}");
            assert!(holds(share::SETTINGS_SECTION, key) && !share::excluded(key), "{key}");
        }
        for key in ROWS {
            let i = extra::start(key).unwrap_or_else(|| panic!("{key}"));
            assert!(extra::STARTS[i].store == extra::Store::Menu && holds(MENU_SECTION, key) && !share::excluded(key), "{key}");
        }
    }

    #[test]
    fn a_profile_has_nothing_but_the_picture() {
        for key in ["language", "first_person", "first_person_fov", "third_person_fov", "hud_scale", "hud_placement", "nvapi_cvv"] {
            assert!(!holds(share::SETTINGS_SECTION, key), "{key}");
        }
        for key in ["display_mode", "monitor", "adapter", "controls", "menu_key", "menu_layout", "see", "text", "dsp_gain", "screenshot_folder", "stream_budget", "card_budget", "achievements"] {
            assert!(!holds(MENU_SECTION, key), "{key}");
        }
        assert!(!holds("controls", "sensitivity") && !holds("controller", "bind_a") && !holds("", "resolution"));
    }

    #[test]
    fn a_name_is_one_line_of_any_letters() {
        assert_eq!(clean("  Mein\t Profil \r\n").as_deref(), Some("Mein Profil"));
        for name in ["夜晚 画质", "Ночь", "Çok hızlı", "a = b", "#1; [x]", "CON"] {
            assert_eq!(clean(name).as_deref(), Some(name));
            // As the menu's file gives it back.
            let line = format!("{} = {name}\n", name_key(3));
            assert_eq!(super::super::pairs(&line).remove("profile_name_3").as_deref(), Some(name));
        }
        assert_eq!([clean(""), clean(" \n\t"), clean("\u{feff}\u{202e}")], [None, None, None]);
        assert_eq!(clean(&"画".repeat(50)).unwrap().chars().count(), NAME_MOST);
    }
}
