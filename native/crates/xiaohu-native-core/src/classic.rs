//! What a player set in Classic, for Native: Classic's two files (`settings.ini` beside its saves, `victory-settings.txt` beside the launcher) are read at
//! each start and never written, and put into Native's words by one table, `shared/classic-settings.txt`, which the launcher reads as well.
//!
//! It lies under everything of Native's own: a variable `XIAOHU_NATIVE_...` comes first, then what the player changed in Native's menu, then this. Of
//! Classic's own the order is Classic's: `victory-settings.txt`, `settings.ini`, what only the launcher's Play page knows, and what Classic does by itself
//! where Native would do something else.
//!
//! Nothing here stops a start: a file that is not there or cannot be read, and a word nobody knows, are left out and named ([`Classic::says`]).
//!
//! | Variable | |
//! |---|---|
//! | `XIAOHU_NATIVE_CLASSIC` | `0`: Native goes by its own files alone |
//! | `XIAOHU_NATIVE_CLASSIC_INI` | Classic's `settings.ini`; else it is looked for where Classic has it |
//! | `XIAOHU_NATIVE_CLASSIC_LINES` | `victory-settings.txt`, the same |
//! | `XIAOHU_NATIVE_CLASSIC_PLAY` | the Play page: `row=word;row=word`, in Classic's names and words |
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

/// The table as the launcher reads it too. What its fields are stands at its top.
pub const TABLE: &str = include_str!("../../../shared/classic-settings.txt");

pub const SWITCH: &str = "XIAOHU_NATIVE_CLASSIC";
pub const INI: &str = "XIAOHU_NATIVE_CLASSIC_INI";
pub const LINES: &str = "XIAOHU_NATIVE_CLASSIC_LINES";
pub const PLAY: &str = "XIAOHU_NATIVE_CLASSIC_PLAY";

/// On with an RTX 50, else off: who knows the card says which.
pub const BY_RAYS: &str = "@rays";
/// On once there is a save, else off.
pub const BY_SAVES: &str = "@saves";

/// What becomes of a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    Same,
    Mapped,
    Part,
    Always,
    Classic,
    Needless,
    Launcher,
}

/// Where a value goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum To {
    /// A line of `settings.ini`.
    Set,
    /// A line of the menu's own file.
    Menu,
    /// A line of `controls.ini`.
    Keys,
    /// A button of the pad.
    Pad,
    /// A variable of this program's.
    Var,
}

/// A line of the table.
#[derive(Clone, Debug)]
pub struct Row {
    pub id: &'static str,
    pub how: How,
    /// Small letters: keys of `settings.ini`. Large: lines of `victory-settings.txt`.
    pub names: Vec<&'static str>,
    pub places: Vec<(To, &'static str)>,
    /// For each of the places its values, as they stand.
    pub values: Vec<&'static str>,
    pub unset: &'static str,
}

/// What a word of Classic's is in Native.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Means {
    Word(String),
    /// As if nothing were chosen.
    Unset,
    OnlyInClassic,
}

fn row_of(line: &'static str) -> Option<Row> {
    let fields: Vec<&str> = line.split('|').map(str::trim).collect();
    let [id, how, names, places, values, unset] = fields[..] else { return None };
    let how = match how {
        "same" => How::Same,
        "mapped" => How::Mapped,
        "part" => How::Part,
        "always" => How::Always,
        "classic" => How::Classic,
        "needless" => How::Needless,
        "launcher" => How::Launcher,
        _ => return None,
    };
    let place = |text: &'static str| {
        let (to, name) = text.trim().split_once(' ')?;
        let to = match to {
            "set" => To::Set,
            "menu" => To::Menu,
            "keys" => To::Keys,
            "pad" => To::Pad,
            "var" => To::Var,
            _ => return None,
        };
        Some((to, name.trim()))
    };
    let several = |text: &'static str| text.split(" + ").map(str::trim).filter(|part| !part.is_empty());
    let places = several(places).map(place).collect::<Option<Vec<_>>>()?;
    let mut values: Vec<_> = several(values).collect();
    // (One list of values is for all of the places.)
    if let [one] = values[..] {
        values = vec![one; places.len()];
    }
    (values.len() == places.len()).then(|| Row { id, how, names: names.split_whitespace().collect(), places, values, unset })
}

/// Every row there is.
pub fn table() -> &'static [Row] {
    static ROWS: OnceLock<Vec<Row>> = OnceLock::new();
    ROWS.get_or_init(|| TABLE.lines().filter(|line| !line.trim().is_empty() && !line.starts_with('#')).filter_map(row_of).collect())
}

/// The parts of a list of values: the words of Classic's, and Native's.
fn parts(values: &'static str) -> impl Iterator<Item = (&'static str, Option<&'static str>)> {
    let values = match values {
        "@switch" => "off,0,false,no;on,1,true,yes",
        "@01" => "off,0,false,no=0;on,1,true,yes=1",
        "@quality" => "low,0;medium,1;high,2;ultra,3",
        _ => values,
    };
    values.split(';').map(str::trim).filter(|part| !part.is_empty()).map(|part| match part.split_once('=') {
        Some((words, native)) => (words.trim(), Some(native.trim())),
        None => (part, None),
    })
}

/// The words a list of values names itself, with what each is in Native. (Of a range its two ends; of `*` nothing.)
pub fn words(values: &'static str) -> Vec<(&'static str, Means)> {
    let named = |words: &'static str| match words.split_once("..") {
        Some((from, to)) => vec![from, to],
        None => words.split(',').map(str::trim).filter(|word| !word.ends_with('*')).collect(),
    };
    parts(values).flat_map(|(words, _)| named(words)).filter_map(|word| Some((word, means(values, word)?))).collect()
}

/// What `said` is in Native; nothing: it is none of the row's words.
pub fn means(values: &'static str, said: &str) -> Option<Means> {
    let number = |text: &str| text.parse::<f64>().ok().filter(|n| n.is_finite());
    let is = |word: &str| word.eq_ignore_ascii_case(said) || matches!((number(word), number(said)), (Some(a), Some(b)) if (a - b).abs() < 1e-4);
    let native = |word: &str| match word {
        "-" => Means::OnlyInClassic,
        "default" => Means::Unset,
        word => Means::Word(word.to_owned()),
    };
    parts(values).find_map(|(words, to)| {
        if let Some((from, last)) = words.split_once("..") {
            if let (Some(from_pct), Some(last_pct)) = (from.strip_suffix('%'), last.strip_suffix('%')) {
                let raw = said.strip_suffix('%')?;
                let within = (number(from_pct)?..=number(last_pct)?).contains(&number(raw)?);
                return within.then(|| native(to.unwrap_or(raw)));
            }
            let within = (number(from)?..=number(last)?).contains(&number(said)?);
            return within.then(|| native(to.unwrap_or(said)));
        }
        let first = words.split(',').next().unwrap_or(words).trim();
        words.split(',').map(str::trim).find_map(|word| match word.strip_suffix('*') {
            // (Whatever begins so is Native's word as it stands, if none is named.)
            Some(begins) => said.get(..begins.len()).is_some_and(|start| start.eq_ignore_ascii_case(begins)).then(|| native(to.unwrap_or(said))),
            None => is(word).then(|| native(to.unwrap_or(first))),
        })
    })
}

/// The place among a PC's cards, by the names a player can choose from, of the one that is wanted: by its number as Native counts them (`#2` is the
/// second), or as in Classic by a part of its name. The place may be behind the last: there is no such card. Of several wishes ([`OR`] between them) the
/// first that names one counts.
///
/// One rule for all who ask: `xiaohu-native.exe`, which makes the programs for a kind of card, the process that compiles, and the game. Where two of them
/// took different cards, one card got the other's programs.
pub fn card_place<T: AsRef<str>>(names: &[T], wanted: &str) -> Option<usize> {
    wanted.split(OR).find_map(|wanted| place_of(names, wanted))
}

/// Between two wishes for a card: what the environment says and what is kept, of which the second counts where the first names no card. No card has it
/// in its name.
pub const OR: char = '|';

fn place_of<T: AsRef<str>>(names: &[T], wanted: &str) -> Option<usize> {
    let wanted = wanted.trim();
    let digits = wanted.trim_start_matches('#');
    // (One or two digits are a card's number and nothing else, also where there is none of that number: a nought is in most names. "4070" is a part of one.)
    if wanted.starts_with('#') || (digits.len() <= 2 && digits.bytes().all(|c| c.is_ascii_digit())) {
        return digits.parse::<usize>().ok().filter(|n| (1..=16).contains(n)).map(|n| n - 1);
    }
    let wanted = wanted.to_lowercase();
    names.iter().position(|name| name.as_ref().to_lowercase().contains(&wanted))
}

/// What Classic has for Native.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Classic {
    set: BTreeMap<String, String>,
    menu: BTreeMap<String, String>,
    keys: BTreeMap<String, String>,
    pads: Vec<(String, String)>,
    vars: Vec<(String, String)>,
    /// Which of them nobody chose for itself: the launcher's mode has them so.
    by_mode: std::collections::BTreeSet<String>,
    /// Chosen in Classic, and only there.
    only_there: Vec<String>,
    /// Words nobody knows, and files that could not be read.
    odd: Vec<String>,
    /// The files it is from.
    from: Vec<PathBuf>,
}

impl Classic {
    /// (Two rows of Classic's may be one here: the first that says something counts.)
    /// Whether it was this one.
    fn give(&mut self, to: To, name: &str, word: String) -> bool {
        let map = match to {
            To::Set => &mut self.set,
            To::Menu => &mut self.menu,
            To::Keys => &mut self.keys,
            To::Pad | To::Var => {
                let all = if to == To::Pad { &mut self.pads } else { &mut self.vars };
                let first = !all.iter().any(|(is, _)| is == name);
                if first {
                    all.push((name.to_owned(), word));
                }
                return first;
            }
        };
        let first = !map.contains_key(name);
        map.entry(name.to_owned()).or_insert(word);
        first
    }

    /// The word for a key of `settings.ini`.
    pub fn setting(&self, key: &str) -> Option<&str> {
        self.set.get(key).map(String::as_str)
    }

    /// Whether the word of this key or row comes from the launcher's mode, and no file has one: a card too small for it goes before it.
    pub fn is_by_mode(&self, name: &str) -> bool {
        self.by_mode.contains(name)
    }

    /// The value of a row of the menu's own file.
    pub fn menu(&self, row: &str) -> Option<&str> {
        self.menu.get(row).map(String::as_str)
    }

    pub fn menu_rows(&self) -> impl Iterator<Item = (&str, &str)> {
        self.menu.iter().map(|(row, value)| (&**row, &**value))
    }

    /// A line of `controls.ini`.
    pub fn key(&self, name: &str) -> Option<&str> {
        self.keys.get(name).map(String::as_str)
    }

    pub fn keys(&self) -> impl Iterator<Item = (&str, &str)> {
        self.keys.iter().map(|(name, value)| (&**name, &**value))
    }

    /// The pad's buttons, combinations and macros, as `settings.ini` has them.
    pub fn pads(&self) -> impl Iterator<Item = (&str, &str)> {
        self.pads.iter().map(|(key, value)| (&**key, &**value))
    }

    /// Variables of this program's that nobody set outside.
    pub fn variables(&self) -> impl Iterator<Item = (&str, &str)> {
        self.vars.iter().map(|(name, value)| (&**name, &**value))
    }

    /// For the log: what came over, what is only in Classic, what was left out.
    pub fn says(&self) -> Vec<String> {
        let mut all = Vec::new();
        if self.from.is_empty() {
            all.push("settings: there are no settings of Classic's here".to_owned());
        } else {
            let files: Vec<_> = self.from.iter().map(|path| path.display().to_string()).collect();
            all.push(format!("settings: Classic's are read, never written: {}", files.join(", ")));
        }
        let pairs = |of: &BTreeMap<String, String>| of.iter().map(|(key, value)| format!("{key} = {value}")).collect::<Vec<_>>();
        let both = |of: &[(String, String)]| of.iter().map(|(key, value)| format!("{key} = {value}")).collect::<Vec<_>>();
        let over = [pairs(&self.set), pairs(&self.menu), pairs(&self.keys), both(&self.pads), both(&self.vars)].concat();
        if !over.is_empty() {
            all.push(format!("settings: from Classic, where Native's own say nothing: {}", over.join(", ")));
        }
        if !self.only_there.is_empty() {
            all.push(format!("settings: chosen in Classic and only there so far: {}", self.only_there.join(", ")));
        }
        all.extend(self.odd.iter().map(|odd| format!("settings: left out of Classic's: {odd}")));
        all
    }
}

/// `row=word;row=word`.
fn pairs(text: &str) -> BTreeMap<String, String> {
    let of = text.split(';').filter_map(|part| part.split_once('='));
    of.map(|(row, word)| (row.trim().to_ascii_lowercase(), word.trim().to_owned())).filter(|(_, word)| !word.is_empty()).collect()
}

/// The lines of Classic's `settings.ini` in their order. A value in quotation marks may have a `;` or `#` in it, as Classic reads it.
fn ini_entries(text: &str) -> Vec<(String, String)> {
    let value = |text: &str| {
        let text = text.trim();
        let quoted = text.strip_prefix('"').and_then(|rest| {
            let ends = |at: &usize| {
                let after = rest[at + 1..].trim_start();
                after.is_empty() || after.starts_with([';', '#'])
            };
            Some(rest[..rest.match_indices('"').map(|(at, _)| at).find(ends)?].to_owned())
        });
        quoted.unwrap_or_else(|| text.split([';', '#']).next().unwrap_or("").trim().to_owned())
    };
    let lines = text.trim_start_matches('\u{feff}').lines().map(str::trim).filter(|line| !line.starts_with([';', '#', '[']));
    lines.filter_map(|line| line.split_once('=')).map(|(key, said)| (key.trim().to_ascii_lowercase(), value(said))).filter(|(key, _)| !key.is_empty()).collect()
}

/// The lines of `victory-settings.txt`: of a name that stands there twice the last. An empty one stays: it takes a choice back.
pub(crate) fn lines_of(text: &str) -> BTreeMap<String, String> {
    let lines = text.trim_start_matches('\u{feff}').lines().map(str::trim).filter(|line| !line.starts_with(['#', ';']));
    let bare = |value: &str| {
        let value = value.trim();
        let within = |mark: char| value.strip_prefix(mark)?.strip_suffix(mark);
        within('"').or_else(|| within('\'')).unwrap_or(value).trim().to_owned()
    };
    lines.filter_map(|line| line.split_once('=')).map(|(name, value)| (name.trim().to_ascii_uppercase(), bare(value))).collect()
}

/// Names from before a row had one of its own, put under today's as Classic does at its start (`resolve_settings_updates` in its `config.rs`): several of
/// them say two things at once. A name of today's that says something stays.
fn older(lines: &mut BTreeMap<String, String>) {
    let mut new: Vec<(&str, String)> = Vec::new();
    {
        let get = |name: &str| lines.get(name).map(|value| value.to_ascii_lowercase()).filter(|value| !value.is_empty());
        let on = |value: &str| matches!(value, "1" | "on" | "true" | "yes");
        let off = |value: &str| matches!(value, "0" | "off" | "false" | "no");
        // (The first of a name counts, as there.)
        let mut put = |name: &'static str, value: &str| {
            if get(name).is_none() && !new.iter().any(|(of, _)| *of == name) {
                new.push((name, value.to_owned()));
            }
        };
        // What upscales, and how large the picture is before.
        let mode = |value: &str| {
            let mode = match value {
                "dlaa" | "native" => "native",
                "ultraquality" | "ultra_quality" | "ultra quality" | "ultra-quality" => "ultra quality",
                "quality" => "quality",
                "balanced" => "balanced",
                "performance" => "performance",
                "ultraperformance" | "ultra_performance" | "ultra performance" | "ultra-performance" => "ultra performance",
                // A part of the width, from the slider of Classic's menu or the launcher's. (A "1" is no size there.)
                part if part.parse::<f64>().is_ok_and(|part| (0.33..1.0).contains(&part)) => part,
                _ => return None,
            };
            Some(mode.to_owned())
        };
        let (row, older_mode) = (get("VICTORY_MENU_DLSS"), get("VICTORY_DLSS_MODE"));
        if get("VICTORY_PC_FSR").is_some_and(|value| on(&value)) {
            put("XIAOHU_UPSCALER", "fsr");
            if let Some(mode) = row.as_deref().and_then(mode).or_else(|| older_mode.as_deref().and_then(mode)) {
                put("XIAOHU_UPSCALER_SCALE", &mode);
            }
        } else if let Some(row) = &row {
            if matches!(&**row, "off" | "0") {
                put("XIAOHU_UPSCALER", "off");
            } else if let Some(mode) = mode(row) {
                put("XIAOHU_UPSCALER", "dlss");
                put("XIAOHU_UPSCALER_SCALE", &mode);
            }
        } else if let Some(dlss) = get("VICTORY_DLSS") {
            if off(&dlss) {
                put("XIAOHU_UPSCALER", "off");
            } else if on(&dlss) {
                put("XIAOHU_UPSCALER", "dlss");
                if let Some(mode) = older_mode.as_deref().and_then(mode) {
                    put("XIAOHU_UPSCALER_SCALE", &mode);
                }
            }
        }
        // Frame generation: how many pictures, and who makes them.
        let times = |value: &str| {
            Some(match value {
                "0" | "off" | "false" | "no" => "off",
                "1" | "2" | "2x" | "on" | "true" | "yes" => "2x",
                "3" | "3x" => "3x",
                "4" | "4x" => "4x",
                "5" | "5x" => "5x",
                "6" | "6x" => "6x",
                _ => return None,
            })
        };
        let number = |value: &str| times(value).is_some_and(|times| times != "off") && !on(value);
        let who = get("VICTORY_MENU_FG_TYPE").and_then(|who| match &*who {
            "dlss" => Some("dlss"),
            "fsr" | "fsr3" | "fsr4" => Some("fsr"),
            "mvfg" | "vfg" => Some("mvfg"),
            "xess" => Some("xess"),
            _ => None,
        });
        if let Some(who) = who {
            put("XIAOHU_FRAME_GENERATOR", who);
        }
        let plain = get("VICTORY_FRAMEGEN");
        let asked = plain.as_deref().is_some_and(|value| on(value) || number(value));
        let refused = plain.as_deref().is_some_and(off);
        let fsr = get("VICTORY_FSR_FRAMEGEN").is_some_and(|value| !off(&value));
        // (Two names of Classic's own maker of pictures: not where DLSS or FSR is chosen.)
        let own = |besides: bool| who == Some("mvfg") || (who.is_none() && !asked && besides);
        let ours: Vec<String> = [("VICTORY_MVFG", own(true)), ("VICTORY_VFG_X", own(!fsr))].into_iter().filter(|(_, may)| *may).filter_map(|(name, _)| get(name)).collect();
        if ours.first().is_some_and(|value| on(value) || number(value)) {
            put("XIAOHU_FRAME_GENERATOR", "mvfg");
        }
        if fsr && !asked {
            put("XIAOHU_FRAME_GENERATOR", "fsr");
        }
        if ours.iter().any(|value| on(value) || number(value)) {
            put("XIAOHU_FRAME_GENERATOR", "mvfg");
        }
        let how_many = if refused && !fsr && !ours.iter().any(|value| !off(value)) {
            Some("off")
        } else {
            let more = get("VICTORY_FRAMEGEN_X").filter(|_| !refused);
            let said = more.as_deref().and_then(times).or_else(|| ours.iter().find_map(|value| times(value)));
            let said = said.or_else(|| plain.as_deref().filter(|value| number(value)).and_then(times));
            let said = said.or_else(|| get("VICTORY_MENU_FRAMEGEN").as_deref().and_then(times));
            said.or_else(|| (plain.as_deref().is_some_and(on) || fsr).then_some("2x"))
        };
        if let Some(how_many) = how_many {
            put("XIAOHU_FRAME_GENERATION", how_many);
        }
        // Reflex, unless the player does without its wait.
        let waits = !["XIAOHU_REFLEX_SLEEP", "VICTORY_REFLEX_SLEEP"].iter().find_map(|name| get(name)).is_some_and(|value| off(&value));
        if let Some(boost) = get("VICTORY_REFLEX_BOOST").filter(|_| waits && get("VICTORY_REFLEX").is_none()) {
            if on(&boost) || boost == "boost" {
                put("XIAOHU_REFLEX", "boost");
            } else if off(&boost) {
                put("XIAOHU_REFLEX", "on");
            }
        }
        // The most frames.
        if let Some(frames) = get("VICTORY_FPS_CAP").or_else(|| get("VICTORY_MENU_FPS"))
            && frames.parse::<u32>().is_ok_and(|n| (10..=1000).contains(&n))
        {
            put("XIAOHU_FRAME_RATE", &frames);
        }
        // The picture's size. (The row of the launcher from before says 1440 by itself, which the smaller console never meant.)
        let named = ["XIAOHU_NATIVE_OUTPUT", "VICTORY_NATIVE_OUTPUT", "XIAOHU_NATIVE_SIZE", "VICTORY_NATIVE_SIZE", "VICTORY_RESOLUTION"].iter().any(|name| get(name).is_some());
        if !named {
            let small = get("VICTORY_MENU_CONSOLE").is_some_and(|console| console == "series-s");
            if get("VICTORY_NATIVE_1440P").is_some_and(|value| on(&value)) {
                put("XIAOHU_RESOLUTION", "2560x1440");
            } else if let Some(size) = get("VICTORY_MENU_RES").filter(|size| !(small && size == "1440")) {
                put("XIAOHU_RESOLUTION", &size);
            }
        }
        // Tearing, the other way round.
        if get("VICTORY_VSYNC").is_none() {
            let tears = get("XIAOHU_TEARING").or_else(|| get("VICTORY_TEARING"));
            let never = get("XIAOHU_NO_TEARING").or_else(|| get("VICTORY_NO_TEARING"));
            match tears {
                Some(tears) if on(&tears) => put("XIAOHU_VSYNC", "off"),
                Some(tears) if off(&tears) => put("XIAOHU_VSYNC", "on"),
                _ if never.is_some_and(|never| on(&never)) => put("XIAOHU_VSYNC", "on"),
                _ => {}
            }
        }
        // A row taken back under its older name.
        for (old, today) in [
            ("VICTORY_MENU_DLSS", "XIAOHU_UPSCALER_SCALE"),
            ("VICTORY_MENU_FRAMEGEN", "XIAOHU_FRAME_GENERATION"),
            ("VICTORY_MENU_FG_TYPE", "XIAOHU_FRAME_GENERATOR"),
            ("VICTORY_MENU_FPS", "XIAOHU_FRAME_RATE"),
        ] {
            let back = lines.get(old).is_some_and(|value| value.is_empty() || (old == "VICTORY_MENU_FG_TYPE" && value.eq_ignore_ascii_case("auto")));
            if back {
                put(today, "");
            }
        }
    }
    for (name, value) in new {
        lines.insert(name.to_owned(), value);
    }
}

/// What Classic has for Native: the Play page's words, the text of its `settings.ini` and that of `victory-settings.txt`.
pub fn translate(play: &str, ini: &str, lines: &str) -> Classic {
    translate_for(play, ini, lines, crate::cards::any())
}

/// `any`: every card is let in ([`crate::cards`]). NVIDIA's do not come first then, so where Classic has a number, which stays behind here, the card the
/// launcher names counts: it looked at the same cards and asks the player about that one.
fn translate_for(play: &str, ini: &str, lines: &str, any: bool) -> Classic {
    let (play, ini, mut lines) = (pairs(play), ini_entries(ini), lines_of(lines));
    older(&mut lines);
    let mut out = Classic::default();
    // (What Classic does by itself comes behind every choice: one row can choose for another.)
    let mut by_itself = Vec::new();
    for row in table().iter().filter(|row| !matches!(row.how, How::Needless | How::Launcher | How::Always)) {
        let Some((said, by_mode)) = said(row, &play, &ini, &lines, &mut out.odd) else {
            by_itself.push(row);
            continue;
        };
        if row.places.is_empty() {
            if !matches!(&*said.to_ascii_lowercase(), "0" | "off" | "false" | "no" | "auto") {
                out.only_there.push(format!("{} = {said}", row.id));
            }
            continue;
        }
        for (&(to, name), values) in row.places.iter().zip(&row.values) {
            match means(values, &said) {
                Some(Means::Word(word)) => {
                    if out.give(to, name, word) && by_mode {
                        out.by_mode.insert(name.to_owned());
                    }
                }
                Some(Means::OnlyInClassic) => {
                    out.only_there.push(format!("{} = {said}", row.id));
                    let named = play.get(row.id).filter(|_| any && row.id == "env_adapter").and_then(|word| means(values, word));
                    if let Some(Means::Word(word)) = named {
                        out.give(to, name, word);
                    }
                }
                Some(Means::Unset) if !row.unset.is_empty() => by_itself.push(row),
                _ => {}
            }
        }
    }
    for row in by_itself.into_iter().filter(|row| !row.unset.is_empty()) {
        for (&(to, name), values) in row.places.iter().zip(&row.values) {
            let word = if row.unset.starts_with('@') { Some(Means::Word(row.unset.to_owned())) } else { means(values, row.unset) };
            if let Some(Means::Word(word)) = word {
                out.give(to, name, word);
            }
        }
    }
    // Combinations of buttons and macros have no line in `victory-settings.txt` and no row.
    let buttons = table().iter().find(|row| matches!(row.places[..], [(To::Pad, _)])).map(|row| row.values[0]);
    let of_a_row = |key: &str| table().iter().any(|row| row.names.contains(&key));
    for (key, value) in ini.iter().filter(|(key, _)| (key.starts_with("bind_") || key.starts_with("macro_")) && !of_a_row(key)) {
        let action = buttons.filter(|_| key.starts_with("bind_")).and_then(|values| means(values, value));
        match action {
            Some(Means::Word(word)) => out.pads.push((key.clone(), word)),
            Some(Means::OnlyInClassic) => out.only_there.push(format!("{key} = {value}")),
            _ => out.pads.push((key.clone(), value.clone())),
        }
    }
    out.only_there.dedup();
    out
}

/// The word of Classic's that somebody chose for a row, and whether only the launcher's mode has it.
fn said(row: &Row, play: &BTreeMap<String, String>, ini: &[(String, String)], lines: &BTreeMap<String, String>, odd: &mut Vec<String>) -> Option<(String, bool)> {
    let known = |word: &str| match row.values.first() {
        Some(values) => means(values, word).is_some(),
        None => true,
    };
    let is_line = |name: &str| name.starts_with(|c: char| c.is_ascii_uppercase());
    let key = row.names.iter().find(|name| !is_line(name));
    let own = key.map(|_| format!("XIAOHU_SETTING_{}", row.id.to_ascii_uppercase()));
    let mut taken_back = false;
    for name in row.names.iter().copied().filter(|name| is_line(name)).chain(own.as_deref()) {
        match lines.get(name).map(String::as_str) {
            None => {}
            Some(word) if word.is_empty() || (word.eq_ignore_ascii_case("default") && !known(word)) => taken_back = true,
            Some(word) if known(word) => return Some((word.to_owned(), false)),
            Some(word) => odd.push(format!("{name}={word}, which is no value of {}", row.id)),
        }
    }
    if !taken_back {
        for (name, word) in ini.iter().rev().filter(|(name, _)| row.names.contains(&&**name)) {
            if word.is_empty() || word.eq_ignore_ascii_case("default") {
                break;
            }
            if known(word) {
                return Some((word.clone(), false));
            }
            odd.push(format!("{name} = {word} in settings.ini, which is no value of {}", row.id));
        }
    }
    // (The Play page may leave out what only says where a row is: `console` for `env_console`.)
    let short = ["env_", "launcher_"].iter().find_map(|begins| row.id.strip_prefix(begins)).unwrap_or(row.id);
    let word = play.get(row.id).or_else(|| play.get(short))?;
    if !known(word) {
        odd.push(format!("{} = {word} of the Play page, which is no value of it", row.id));
        return None;
    }
    Some((word.clone(), true))
}

/// Where Classic's two files are, if they are there: as named, else in Classic's usual places. `beside`: the folder of the program that asks.
fn files(var: impl Fn(&str) -> Option<OsString>, beside: Option<&Path>) -> (Option<PathBuf>, Option<PathBuf>) {
    let named = |name: &str| var(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    let there = |path: PathBuf| path.is_file().then_some(path);
    let home = named("XIAOHU_HOME").or_else(|| named("VICTORY_HOME")).or_else(|| Some(named("LOCALAPPDATA")?.join("victory")));
    let lines = named(LINES).or_else(|| {
        const NAME: &str = "victory-settings.txt";
        let said = ["XIAOHU_SETTINGS_FILE", "VICTORY_SETTINGS_FILE", "VICTORY_MENU_FILE"].iter().filter_map(|name| named(name));
        // (The program is some folders below the launcher's.)
        let above = beside.into_iter().flat_map(|folder| folder.ancestors().take(4)).map(|folder| folder.join(NAME));
        said.chain(above).chain(home.iter().map(|home| home.join(NAME))).find_map(there)
    });
    let ini = named(INI).or_else(|| {
        // (A folder for Classic's data may stand in those lines.)
        let in_lines = || {
            let text = crate::text::read(lines.as_deref()?).ok()?;
            let all = lines_of(&text);
            ["XIAOHU_DATA_DIR", "VICTORY_DATA_DIR"].iter().find_map(|name| all.get(*name)).filter(|value| !value.is_empty()).map(PathBuf::from)
        };
        let data = named("XIAOHU_DATA_DIR").or_else(|| named("VICTORY_DATA_DIR")).or_else(in_lines).or_else(|| Some(home.as_ref()?.join("data")))?;
        there(data.join("7952987A").join("settings.ini"))
    });
    (ini, lines)
}

/// The two files as this process finds them.
pub fn found() -> (Option<PathBuf>, Option<PathBuf>) {
    let own = std::env::current_exe().ok();
    files(|name| std::env::var_os(name), own.as_deref().and_then(Path::parent))
}

/// Reads them. Whatever is wrong with one of them is said, and it counts as empty.
fn read() -> Classic {
    if std::env::var(SWITCH).is_ok_and(|said| matches!(&*said.trim().to_ascii_lowercase(), "0" | "off" | "false" | "no")) {
        return Classic { odd: vec![format!("everything, as {SWITCH} asks")], ..Classic::default() };
    }
    let (ini, lines) = found();
    let (mut from, mut odd) = (Vec::new(), Vec::new());
    let mut text = |path: Option<PathBuf>| {
        let Some(path) = path else { return String::new() };
        match crate::patience::Patience::of(Duration::from_secs(1)).with(|| crate::text::read(&path)) {
            // (A file of nothing but zeros, as a PC that lost its power leaves one, is no text.)
            Ok(text) if !text.contains('\0') => {
                from.push(path);
                text
            }
            Ok(_) => {
                odd.push(format!("{}: it has bytes that are no text", path.display()));
                String::new()
            }
            Err(e) => {
                odd.push(format!("{}: {e}", path.display()));
                String::new()
            }
        }
    };
    let (ini, lines) = (text(ini), text(lines));
    let mut classic = translate(&std::env::var(PLAY).unwrap_or_default(), &ini, &lines);
    odd.append(&mut classic.odd);
    Classic { from, odd, ..classic }
}

static READ: OnceLock<Classic> = OnceLock::new();

/// Reads Classic's files, once for this process. (Whoever never calls this, as a test, has nothing of Classic's.)
pub fn begin() -> &'static Classic {
    READ.get_or_init(read)
}

/// What [`begin`] read; empty before.
pub fn carried() -> &'static Classic {
    static NONE: OnceLock<Classic> = OnceLock::new();
    READ.get().unwrap_or_else(|| NONE.get_or_init(Classic::default))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Scratch;

    fn lines_in_the_file() -> impl Iterator<Item = &'static str> {
        TABLE.lines().filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
    }

    #[test]
    fn every_line_of_the_table_is_a_row_and_each_row_is_there_once() {
        for line in lines_in_the_file() {
            assert!(row_of(line).is_some(), "{line}");
        }
        let mut ids: Vec<_> = table().iter().map(|row| row.id).collect();
        assert!(ids.len() >= 241, "{}", ids.len());
        ids.sort_unstable();
        let all = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), all);
    }

    /// Whatever stands in a row can be asked for by any of its names, and comes out at its places.
    #[test]
    fn every_word_of_every_row_goes_over() {
        for row in table() {
            let native = matches!(row.how, How::Same | How::Mapped | How::Part);
            assert_eq!(native, !row.places.is_empty(), "{}: places", row.id);
            assert!(row.places.is_empty() || !row.names.is_empty(), "{}: names", row.id);
            assert!(row.unset.is_empty() || row.unset.starts_with('@') || means(row.values[0], row.unset).is_some(), "{}: unset", row.id);
            let Some(first) = row.values.first() else { continue };
            let has = |of: How, is: bool| assert!(!is || row.how == of, "{}: {:?}", row.id, row.how);
            has(How::Part, words(first).iter().any(|(_, is)| *is == Means::OnlyInClassic) || first.contains("=-"));
            for (word, _) in words(first) {
                for name in &row.names {
                    let line = name.starts_with(|c: char| c.is_ascii_uppercase());
                    let out = if line { translate("", "", &format!("{name}={word}\n")) } else { translate("", &format!("[picture]\n{name} = {word}\n"), "") };
                    assert!(out.odd.is_empty(), "{name}={word}: {:?}", out.odd);
                    for (&(to, place), values) in row.places.iter().zip(&row.values) {
                        let is = match to {
                            To::Set => out.setting(place),
                            To::Menu => out.menu(place),
                            To::Keys => out.key(place),
                            To::Pad => out.pads().find(|(key, _)| *key == place).map(|(_, word)| word),
                            To::Var => out.variables().find(|(var, _)| *var == place).map(|(_, word)| word),
                        };
                        match means(values, word) {
                            Some(Means::Word(want)) => assert_eq!(is, Some(&*want), "{name}={word} -> {place}"),
                            Some(Means::OnlyInClassic) => assert!(out.only_there.iter().any(|only| only.starts_with(row.id)), "{name}={word}"),
                            Some(Means::Unset) => {}
                            None => panic!("{}: {word} has nothing for {place}", row.id),
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn rows_without_a_place_change_nothing() {
        for row in table().iter().filter(|row| row.places.is_empty()) {
            for name in &row.names {
                let out = translate("", &format!("{} = strong\n", name.to_ascii_lowercase()), &format!("{name}=strong\n"));
                let usual = translate("", "", "");
                assert_eq!((&out.set, &out.menu, &out.keys, &out.vars, &out.pads), (&usual.set, &usual.menu, &usual.keys, &usual.vars, &usual.pads), "{name}");
                assert_eq!(out.only_there.len(), usize::from(row.how == How::Classic), "{name}");
            }
        }
    }

    /// Classic's own code has no row that the table does not. (The folder is there in the tree of both.)
    #[test]
    fn no_row_of_classics_is_forgotten() {
        let classic = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../crates");
        let mut seen = 0;
        for file in ["xiaohu-game/src/settings.rs", "xiaohu-hle/src/settings.rs"] {
            let Ok(text) = std::fs::read_to_string(classic.join(file)) else { continue };
            let text = text.split("\nmod tests {").next().unwrap_or_default().to_owned();
            let quoted = |rest: &str| rest.trim_start().strip_prefix('"').and_then(|rest| Some(rest.split_once('"')?.0.to_owned()));
            for begins in [" key: \"", " untested(", " picture(", " fov("] {
                for (at, _) in text.match_indices(begins) {
                    let rest = &text[at + begins.trim_end_matches('"').len()..];
                    let Some(key) = quoted(rest).filter(|key| !key.is_empty() && key.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')) else { continue };
                    assert!(table().iter().any(|row| row.names.contains(&&*key)), "{key} of {file} has no line in classic-settings.txt");
                    seen += 1;
                }
            }
        }
        assert!(seen == 0 || seen > 150, "{seen}");
    }

    #[test]
    fn the_render_scale_s_numbers_come_over_as_they_are() {
        for percent in 34..=99 {
            let part = format!("0.{percent}");
            for more in ["", "XIAOHU_UPSCALER=fsr\n", "VICTORY_PC_FSR=1\n"] {
                let out = translate("", "", &format!("{more}VICTORY_MENU_DLSS={part}\n"));
                assert_eq!(out.setting("upscaler_mode"), Some(&*part), "{more}{part}");
            }
            assert_eq!(translate("", &format!("upscaler_mode = {part}\n"), "").setting("upscaler_mode"), Some(&*part));
        }
        assert_eq!(translate("", "", "VICTORY_MENU_DLSS=1\n").setting("upscaler_mode"), None);
    }

    #[test]
    fn the_order_is_classics() {
        let ini = "[picture]\nresolution = 1920x1080\nresolution = 2560x1440\nresolution = huge\nhdr = on ; for the TV\ntaa = default\n[untested]\nlod_scale = 2\n";
        // Of its file the last line that is one of the values; the Play page only where nothing is said.
        let out = translate("resolution=3840x2160;upscaler_mode=balanced;taa=1;nothing=1;broken", ini, "");
        assert_eq!((out.setting("resolution"), out.setting("hdr"), out.setting("upscaler_mode")), (Some("2560x1440"), Some("on"), Some("balanced")));
        assert_eq!((out.setting("taa"), out.setting("object_detail_distance")), (Some("1"), Some("2")));
        assert_eq!(out.odd.len(), 1, "{:?}", out.odd);
        let out = translate("console=series-s;launcher_ram16_profile=1;frame_generation=9x", "", "");
        assert_eq!((out.menu("console"), out.menu("ram_trim"), out.odd.len()), (Some("series-s"), Some("soft"), 1));
        // What the mode says is known from what somebody chose, in either file.
        let mode = "console=series-x;resolution=2560x1440;frame_generation=2x;upscaler_mode=balanced";
        let out = translate(mode, "frame_generation = 2x\n", "XIAOHU_RESOLUTION=1440p\n");
        assert_eq!(["console", "resolution", "frame_generation", "upscaler_mode", "ray_tracing", "nothing"].map(|key| out.is_by_mode(key)), [true, false, false, true, false, false]);
        // The launcher's lines before it, the first name first, and an empty one takes the choice back.
        let out = translate("", ini, "VICTORY_RESOLUTION=1280x720\nXIAOHU_RESOLUTION=1440p\nXIAOHU_HDR=\n");
        assert_eq!((out.setting("resolution"), out.setting("hdr")), (Some("2560x1440"), None));
        // A word nobody knows is passed by, not taken.
        let out = translate("", ini, "XIAOHU_RESOLUTION=9999x1\nXIAOHU_HDR=perhaps\nVICTORY_HDR=0\n");
        assert_eq!((out.setting("resolution"), out.setting("hdr"), out.odd.len()), (Some("2560x1440"), Some("off"), 3));
        // Lines of rows that have no name of their own.
        assert_eq!(translate("", "gamma = 3\n", "XIAOHU_SETTING_GAMMA=20\n").setting("gamma"), Some("20"));
    }

    #[test]
    fn what_is_another_way_round_comes_out_right() {
        let tears = |text| translate("", "", text).menu("tearing").map(str::to_owned);
        assert_eq!(["XIAOHU_VSYNC=1", "XIAOHU_VSYNC=0", "XIAOHU_TEARING=0", "VICTORY_TEARING=1", "XIAOHU_NO_TEARING=1", "XIAOHU_NO_TEARING=0", ""].map(tears), [Some("0"), Some("1"), Some("0"), Some("1"), Some("0"), None, None].map(|v| v.map(str::to_owned)));
        assert_eq!(translate("", "vsync = on\n", "").menu("tearing"), Some("0"));
        let weather = |word: &str| {
            let out = translate("", &format!("weather = {word}\n"), "");
            (out.setting("weather").map(str::to_owned), out.variables().map(|(_, value)| value.to_owned()).collect::<String>())
        };
        assert_eq!(["game", "story", "varied"].map(weather), [("game", ""), ("game", "1"), ("varied", "0")].map(|(a, b)| (Some(a.to_owned()), b.to_owned())));
        assert_eq!(translate("", "frame_rate = uncapped\n", "").setting("frame_rate"), Some("unlimited"));
        assert_eq!(translate("", "frame_rate = 90\n", "").setting("frame_rate"), Some("90"));
        assert_eq!(translate("", "frame_rate = 9\n", "").setting("frame_rate"), None);
        assert_eq!(translate("", "global_illumination_quality = ultra\n", "").setting("global_illumination_quality"), Some("high"));
    }

    #[test]
    fn what_classic_does_by_itself_counts_where_nobody_chose() {
        let out = translate("", "", "");
        assert_eq!((out.setting("ray_tracing"), out.setting("skip_intro"), out.setting("upscaler_sharpening")), (Some(BY_RAYS), Some(BY_SAVES), None));
        assert_eq!((out.menu("ds_triggers"), out.key("trigger_vibration_strength")), (None, None));
        // (And nothing else: with no word of the player's Native is as it is by itself.)
        assert_eq!((out.set.len(), out.menu.len(), out.keys.len(), out.vars.len(), out.pads.len()), (2, 0, 0, 0, 0), "{out:?}");
        let ray = |text| translate("", "ray_tracing = on\n", text).setting("ray_tracing").map(str::to_owned);
        assert_eq!(["", "XIAOHU_HW_RT=0", "VICTORY_HW_RT=auto", "VICTORY_HW_RT="].map(ray), ["hardware", "off", BY_RAYS, BY_RAYS].map(|v| Some(v.to_owned())));
    }

    #[test]
    fn explicit_classic_trigger_choices_still_carry_over() {
        let off_ini = translate("", "ds5_triggers = off\nxbox_triggers = off\n", "");
        assert_eq!((off_ini.menu("ds_triggers"), off_ini.key("trigger_vibration_strength")), (Some("0"), Some("0")));
        let off_lines = translate("", "", "XIAOHU_DS_TRIGGERS=0\nXIAOHU_XBOX_TRIGGER_RUMBLE=0\n");
        assert_eq!((off_lines.menu("ds_triggers"), off_lines.key("trigger_vibration_strength")), (Some("0"), Some("0")));
        let on_ini = translate("", "ds5_triggers = on\nxbox_triggers = on\n", "");
        assert_eq!((on_ini.menu("ds_triggers"), on_ini.key("trigger_vibration_strength")), (Some("1"), Some("100")));
        let cleared = translate("", "ds5_triggers = off\nxbox_triggers = off\n", "XIAOHU_DS_TRIGGERS=\nXIAOHU_XBOX_TRIGGER_RUMBLE=\n");
        assert_eq!((cleared.menu("ds_triggers"), cleared.key("trigger_vibration_strength")), (None, None));
    }


    /// The names the launcher and the menu of Classic write, beside today's.
    #[test]
    fn older_names_say_what_they_said_in_classic() {
        let of = |text: &str| {
            let out = translate("", "", text);
            ["upscaler", "upscaler_mode", "frame_generation", "frame_generator"].map(|key| out.setting(key).unwrap_or("").to_owned())
        };
        for (text, want) in [
            // What the F1 menu writes for each of its choices.
            ("VICTORY_UPSCALER=\nVICTORY_MENU_DLSS=off\nVICTORY_PC_FSR=\n", ["off", "", "", ""]),
            ("VICTORY_UPSCALER=fsr\nVICTORY_PC_FSR=1\nVICTORY_MENU_DLSS=ultraquality\n", ["fsr", "ultra quality", "", ""]),
            ("VICTORY_UPSCALER=dlss\nVICTORY_PC_FSR=\nVICTORY_MENU_DLSS=dlaa\n", ["dlss", "native", "", ""]),
            ("VICTORY_MENU_FRAMEGEN=3\nVICTORY_MENU_FG_TYPE=fsr\n", ["", "", "3x", "fsr"]),
            ("VICTORY_MENU_FRAMEGEN=0\nVICTORY_MENU_FG_TYPE=auto\n", ["", "", "off", ""]),
            ("VICTORY_MENU_FRAMEGEN=2\nVICTORY_MENU_FG_TYPE=xess\n", ["", "", "2x", "xess"]),
            ("VICTORY_FRAMEGEN=0\n", ["", "", "off", ""]),
            ("VICTORY_FRAMEGEN=1\nVICTORY_FRAMEGEN_X=4\n", ["", "", "4x", ""]),
            ("VICTORY_FSR_FRAMEGEN=4\n", ["", "", "2x", "fsr"]),
            ("VICTORY_DLSS=1\nVICTORY_DLSS_MODE=balanced\n", ["dlss", "balanced", "", ""]),
            ("XIAOHU_UPSCALER=fsr\nVICTORY_MENU_DLSS=quality\n", ["fsr", "quality", "", ""]),
        ] {
            assert_eq!(of(text), want, "{text}");
        }
        // (XeSS does not upscale in Native: its own choice, and said.)
        let out = translate("", "upscaler = xess\n", "VICTORY_MVFG=2\n");
        assert_eq!((out.setting("upscaler"), out.setting("frame_generator"), out.setting("frame_generation")), (None, Some("mvfg"), Some("2x")));
        assert_eq!(out.only_there, ["upscaler = xess"]);
        let size = |text| translate("", "", text).setting("resolution").map(str::to_owned);
        assert_eq!(["VICTORY_MENU_RES=1440", "VICTORY_MENU_RES=1440\nVICTORY_MENU_CONSOLE=series-s", "VICTORY_MENU_RES=4k", "VICTORY_NATIVE_1440P=1"].map(size), [Some("2560x1440"), None, Some("3840x2160"), Some("2560x1440")].map(|v| v.map(str::to_owned)));
        assert_eq!(translate("", "", "VICTORY_MENU_FPS=1000\nVICTORY_FRAME_INTERVAL_MS=0\n").setting("frame_rate"), Some("unlimited"));
        assert_eq!(translate("", "frame_rate = 60\n", "VICTORY_MENU_FPS=\n").setting("frame_rate"), None);
        assert_eq!(translate("", "", "VICTORY_REFLEX_BOOST=1\n").setting("reflex"), Some("boost"));
        assert_eq!(translate("", "", "VICTORY_REFLEX=on\nVICTORY_REFLEX_BOOST=1\n").setting("reflex"), Some("on"));
    }

    #[test]
    fn the_pads_buttons_go_over_with_their_combinations() {
        let ini = "[controller]\nbind_a = pad:b\nbind_x = key:e\nbind_view = perf_panel\nbind_create_x = perf_panel\nbind_create_y = key:q\nmacro_1 = a 50, wait 20, b\nbind_y = default\n";
        let out = translate("", ini, "XIAOHU_PAD_BIND_B=menu\nXIAOHU_PAD_BIND_A=\n");
        let pads: Vec<_> = out.pads().collect();
        assert_eq!(pads, [("bind_b", "menu"), ("bind_view", "stats_panel"), ("bind_create_x", "stats_panel"), ("macro_1", "a 50, wait 20, b")]);
        assert_eq!(out.only_there, ["bind_x = key:e", "bind_create_y = key:q"]);
    }

    #[test]
    fn values_are_read_as_classic_reads_them() {
        let ini = "\u{feff}; mine\r\na = \"D:\\My #1; games\" ; note\r\nB=x;note\r\nc = \"no end\r\n[d]\r\ne\r\n= 3\r\n";
        let of: Vec<_> = ini_entries(ini);
        let is: Vec<_> = of.iter().map(|(key, value)| (&**key, &**value)).collect();
        assert_eq!(is, [("a", "D:\\My #1; games"), ("b", "x"), ("c", "\"no end")]);
        let lines = lines_of("\u{feff}# x\nvictory_hdr = \"1\"\nVICTORY_HDR='0'\n;c=1\nXIAOHU_A=\n");
        assert_eq!(lines.into_iter().collect::<Vec<_>>(), [("VICTORY_HDR".to_owned(), "0".to_owned()), ("XIAOHU_A".to_owned(), String::new())]);
    }

    #[test]
    fn a_card_is_wanted_by_its_number_or_a_part_of_its_name() {
        let cards = ["NVIDIA GeForce RTX 4070", "AMD Radeon(TM) Graphics"];
        for (wanted, place) in [("#1", Some(0)), ("2", Some(1)), (" #2 ", Some(1)), ("radeon", Some(1)), ("4070", Some(0)), ("RTX 4070", Some(0)), ("#5", Some(4))] {
            assert_eq!(card_place(&cards, wanted), place, "{wanted}");
        }
        // (The first that names one.)
        for (wanted, place) in [("auto|#2", Some(1)), ("0|radeon", Some(1)), ("#1|#2", Some(0)), ("|2", Some(1)), ("auto|own", None)] {
            assert_eq!(card_place(&cards, wanted), place, "{wanted}");
        }
        for wanted in ["", "#", "#0", "0", " 0 ", "00", "17", "70", "#70", "#4070", "0|0", "arc", "own", "default"] {
            assert_eq!(card_place(&cards, wanted), None, "{wanted}");
        }
    }

    /// A laptop whose processor's own card stands first with Windows, and second here.
    #[test]
    fn a_number_out_of_classics_file_chooses_no_card() {
        let cards = ["NVIDIA GeForce RTX 4060 Laptop GPU", "AMD Radeon 780M Graphics"];
        let drawn_with = |line: &str| {
            let out = translate("", "", line);
            (out.setting("adapter").and_then(|wanted| card_place(&cards, wanted)), out.only_there.len())
        };
        // (None: the first card, NVIDIA's; and the log says that the number stayed behind.)
        for line in ["XIAOHU_ADAPTER=#2", "VICTORY_ADAPTER=2", "XIAOHU_ADAPTER=\"#1\"", "XIAOHU_ADAPTER=0"] {
            assert_eq!(drawn_with(line), (None, 1), "{line}");
        }
        for (line, place) in [("XIAOHU_ADAPTER=RTX 4060", 0), ("XIAOHU_ADAPTER=4060", 0), ("VICTORY_ADAPTER=geforce", 0), ("XIAOHU_ADAPTER=radeon", 1)] {
            assert_eq!(drawn_with(line), (Some(place), 0), "{line}");
        }
        assert_eq!(drawn_with(""), (None, 0));
        // The launcher names NVIDIA's card where nobody else names one.
        assert_eq!(translate("env_adapter=NVIDIA GeForce RTX 4060 Laptop GPU", "", "").setting("adapter"), Some("NVIDIA GeForce RTX 4060 Laptop GPU"));
        // With every card let in it is the launcher's behind a number of Classic's, and behind no name.
        let launchers = |line: &str, any: bool| translate_for("env_adapter=AMD Radeon RX 7800 XT", "", line, any).setting("adapter").map(str::to_owned);
        assert_eq!(launchers("XIAOHU_ADAPTER=#2", true).as_deref(), Some("AMD Radeon RX 7800 XT"));
        assert_eq!(launchers("XIAOHU_ADAPTER=#2", false), None);
        assert_eq!([launchers("XIAOHU_ADAPTER=4060", true).as_deref(), launchers("", true).as_deref()], [Some("4060"), Some("AMD Radeon RX 7800 XT")]);
        // A number set for Native itself counts, as the player sees the cards numbered in its menu.
        assert_eq!([card_place(&cards, "#1"), card_place(&cards, "#2")], [Some(0), Some(1)]);
    }

    /// A row that says a variable of Native's gets the value names one that something here reads.
    #[test]
    fn every_variable_of_the_table_is_read_somewhere() {
        fn sources(folder: &Path, all: &mut Vec<String>) {
            for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    sources(&path, all);
                } else if path.extension().is_some_and(|end| end == "rs") && path.file_name().is_some_and(|name| name != "classic.rs") {
                    all.extend(std::fs::read_to_string(&path));
                }
            }
        }
        let mut all = Vec::new();
        sources(&Path::new(env!("CARGO_MANIFEST_DIR")).join(".."), &mut all);
        for row in table() {
            for (_, name) in row.places.iter().filter(|(to, _)| *to == To::Var) {
                assert!(all.iter().any(|text| text.contains(&format!("\"{name}\""))), "{}: nothing reads {name}", row.id);
            }
        }
    }

    /// Whatever stands in the files, the start goes on.
    #[test]
    fn nonsense_stops_nothing() {
        for text in ["", "=", "====\n;;;=;\n\"\"\"=\"", "resolution\nresolution =\nresolution = \"\n", "\u{0}\u{fffd}=\u{fffd}", "frame_rate = nan\nframe_rate = inf\nexposure = 1e999\n", "bind_ = ü\nmacro_ = ü\nbind_a = pä:b\n"] {
            let out = translate(text, text, text);
            assert_eq!((out.setting("resolution"), out.setting("frame_rate"), out.setting("exposure")), (None, None, None), "{text:?}");
            let _ = out.says();
        }
        let long = format!("resolution = {}\n", "9".repeat(1 << 20));
        assert_eq!(translate("", &long, &long).setting("resolution"), None);
    }

    #[test]
    fn the_files_are_found_where_classic_has_them_and_nothing_is_written() {
        let at = Scratch::new("classic-files");
        let (home, app) = (at.0.join("victory"), at.0.join("app"));
        let (title, elsewhere, program) = (home.join("data/7952987A"), at.0.join("mine/7952987A"), app.join("target/native"));
        for folder in [&title, &elsewhere, &program] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let write = |path: PathBuf, text: &str| {
            std::fs::write(&path, text).unwrap();
            path
        };
        let local = at.0.clone();
        let find = |more: &[(&str, PathBuf)]| files(|name| more.iter().find(|(is, _)| *is == name).map(|(_, path)| path.clone().into_os_string()).or_else(|| (name == "LOCALAPPDATA").then(|| local.clone().into_os_string())), Some(&program));
        assert_eq!(find(&[]), (None, None));
        let ini = write(title.join("settings.ini"), "hdr = on\n");
        let old = write(home.join("victory-settings.txt"), "A=1\n");
        assert_eq!(find(&[]), (Some(ini.clone()), Some(old)));
        // The launcher's folder before it, and the folder those lines name for the data.
        let own = write(app.join("victory-settings.txt"), &format!("XIAOHU_DATA_DIR={}\n", at.0.join("mine").display()));
        assert_eq!(find(&[]), (None, Some(own.clone())));
        let other = write(elsewhere.join("settings.ini"), "hdr = off\n");
        assert_eq!(find(&[]), (Some(other), Some(own.clone())));
        assert_eq!(find(&[(INI, ini.clone()), (LINES, at.0.join("none.txt"))]), (Some(ini.clone()), Some(at.0.join("none.txt"))));
        assert_eq!((std::fs::read_to_string(&ini).unwrap(), std::fs::read_dir(&title).unwrap().count()), ("hdr = on\n".to_owned(), 1));
    }

    #[test]
    fn upscaler_sharpening_keeps_native_default_when_unset_and_honors_explicit_choices() {
        // Untouched or explicitly reset to default: Native keeps its own 0.2 default.
        assert_eq!(translate("", "", "").setting("upscaler_sharpening"), None);
        assert_eq!(translate("", "[picture]\nupscaler_sharpening = default\n", "").setting("upscaler_sharpening"), None);
        assert_eq!(translate("", "[picture]\nupscaler_sharpening = off\n", "VICTORY_NIS_SHARPEN=\n").setting("upscaler_sharpening"), None);
        assert_eq!(translate("", "", "VICTORY_NIS_SHARPEN=default\n").setting("upscaler_sharpening"), None);
        // Explicit off or numeric values in Classic files stay honored.
        for word in ["off", "0", "false", "no"] {
            assert_eq!(translate("", &format!("[picture]\nupscaler_sharpening = {word}\n"), "").setting("upscaler_sharpening"), Some("off"), "ini {word}");
            assert_eq!(translate("", "", &format!("VICTORY_NIS_SHARPEN={word}\n")).setting("upscaler_sharpening"), Some("off"), "lines {word}");
        }
        // (Nought is off.)
        assert_eq!(translate("", "", "XIAOHU_SHARPENING=0.0\n").setting("upscaler_sharpening"), Some("off"));
        assert_eq!(translate("", "[picture]\nupscaler_sharpening = 0.25\n", "").setting("upscaler_sharpening"), Some("0.25"));
        assert_eq!(translate("", "", "XIAOHU_SHARPENING=on\n").setting("upscaler_sharpening"), Some("0.5"));
        // Play-page start value (0.2) applies only when the player made no explicit choice.
        let play = translate("upscaler_sharpening=0.2", "", "");
        assert_eq!((play.setting("upscaler_sharpening"), play.is_by_mode("upscaler_sharpening")), (Some("0.2"), true));
        let explicit = translate("upscaler_sharpening=0.2", "[picture]\nupscaler_sharpening = off\n", "");
        assert_eq!((explicit.setting("upscaler_sharpening"), explicit.is_by_mode("upscaler_sharpening")), (Some("off"), false));
        let lines = translate("upscaler_sharpening=0.2", "", "VICTORY_NIS_SHARPEN=off\n");
        assert_eq!((lines.setting("upscaler_sharpening"), lines.is_by_mode("upscaler_sharpening")), (Some("off"), false));
    }

    #[test]
    fn console_and_ram_profile_rows_preserve_mode_defaults_when_unset() {
        // Untouched or cleared back to empty: the mode stays by_mode=true (so 8 GB cards still clamp Series X -> Series S).
        let mode = "console=series-x;launcher_ram16_profile=1";
        let untouched = translate(mode, "", "");
        assert_eq!((untouched.menu("console"), untouched.is_by_mode("console"), untouched.menu("ram_trim"), untouched.is_by_mode("ram_trim")), (Some("series-x"), true, Some("soft"), true));
        let cleared = translate(mode, "[xiaohu]\nconsole = series_x\nram_profile = off\n", "XIAOHU_CONSOLE=\nVICTORY_MENU_CONSOLE=\nXIAOHU_RAM16_PROFILE=\nVICTORY_RAM16_PROFILE=\n");
        assert_eq!((cleared.menu("console"), cleared.is_by_mode("console"), cleared.menu("ram_trim"), cleared.is_by_mode("ram_trim")), (Some("series-x"), true, Some("soft"), true));
        // Explicit choice in either file beats the mode and marks by_mode=false; cleared alias does not hide XIAOHU_RAM16_PROFILE=1.
        let explicit = translate("console=series-s", "[xiaohu]\nconsole = series_x\n", "VICTORY_RAM16_PROFILE=\nXIAOHU_RAM16_PROFILE=1\n");
        assert_eq!((explicit.menu("console"), explicit.is_by_mode("console"), explicit.menu("ram_trim"), explicit.is_by_mode("ram_trim")), (Some("series-x"), false, Some("soft"), false));
        assert!(explicit.odd.is_empty(), "{:?}", explicit.odd);
    }

    #[test]
    fn fg_room_maps_from_classic_lines_and_ini_to_native_menu() {
        assert_eq!(translate("", "", "").menu("fg_room"), None);
        assert_eq!(translate("", "", "XIAOHU_FG_ROOM=1\n").menu("fg_room"), Some("1"));
        assert_eq!(translate("", "", "VICTORY_FG_ROOM=on\n").menu("fg_room"), Some("1"));
        assert_eq!(translate("", "", "XIAOHU_FG_ROOM=0\n").menu("fg_room"), Some("0"));
        assert_eq!(translate("", "[xiaohu]\nfg_room = on\n", "").menu("fg_room"), Some("1"));
        assert_eq!(translate("", "[xiaohu]\nfg_room = off\n", "").menu("fg_room"), Some("0"));
    }

    #[test]
    fn classic_shadow_choices_carry_over_to_native_vars() {
        // Untouched Classic files leave all three unset.
        let empty = translate("", "", "");
        assert_eq!(empty.variables().count(), 0);

        // Player's Classic choices (including percent shadow_sharpness = 100%, steady_shadows = 1, sharp_shadows = 1).
        let ini = "[picture]\nshadow_sharpness = 100%\n[xiaohu]\nsteady_shadows = 1\nsharp_shadows = 1\n";
        let out = translate("", ini, "");
        let vars: BTreeMap<_, _> = out.variables().collect();
        assert_eq!(vars.get("XIAOHU_NATIVE_SHADOW_SHARPNESS"), Some(&"100"));
        assert_eq!(vars.get("XIAOHU_NATIVE_STEADY_INDIRECT_LIGHT"), Some(&"1"));
        assert_eq!(vars.get("XIAOHU_NATIVE_SHARP_SHADOWS"), Some(&"1"));
        assert!(out.only_there.is_empty(), "{:?}", out.only_there);

        // victory-settings.txt lines (including plain numbers, % values, off, strong) also map cleanly.
        let lines = "XIAOHU_SHADOW_SHARPNESS=75%\nXIAOHU_GI_FRESH=strong\nVICTORY_SHARP_SHADOWS=off\n";
        let out = translate("", "", lines);
        let vars: BTreeMap<_, _> = out.variables().collect();
        assert_eq!(vars.get("XIAOHU_NATIVE_SHADOW_SHARPNESS"), Some(&"75"));
        assert_eq!(vars.get("XIAOHU_NATIVE_STEADY_INDIRECT_LIGHT"), Some(&"1"));
        assert_eq!(vars.get("XIAOHU_NATIVE_SHARP_SHADOWS"), Some(&"0"));

        let off = translate("", "[picture]\nshadow_sharpness = off\n", "");
        assert_eq!(off.variables().collect::<Vec<_>>(), [("XIAOHU_NATIVE_SHADOW_SHARPNESS", "0")]);
        let plain = translate("", "[picture]\nshadow_sharpness = 35\n", "");
        assert_eq!(plain.variables().collect::<Vec<_>>(), [("XIAOHU_NATIVE_SHADOW_SHARPNESS", "35")]);
    }
}
