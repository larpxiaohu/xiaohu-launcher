//! In-process display language. Protocol text and saved option values are kept in English.

use std::borrow::Cow;
use std::fmt::Display;
use std::sync::atomic::{AtomicUsize, Ordering};

pub const LANGUAGE: &str = "XIAOHU_NATIVE_LANGUAGE";

struct Catalog {
    tag: &'static str,
    name: &'static str,
    aliases: &'static [&'static str],
    messages: &'static [(&'static str, &'static str)],
}

impl Catalog {
    fn message(&self, key: &str) -> Option<&'static str> {
        let index = self.messages.binary_search_by_key(&key, |&(key, _)| key).ok()?;
        Some(self.messages[index].1)
    }
}

include!(concat!(env!("OUT_DIR"), "/locales.rs"));

const UNSET: usize = usize::MAX;
static SELECTED: AtomicUsize = AtomicUsize::new(UNSET);

fn find_index(tag: &str) -> Option<usize> {
    let tag = tag.trim().split(['.', '@']).next().unwrap_or_default();
    let tag = if tag.contains('_') { Cow::Owned(tag.replace('_', "-")) } else { Cow::Borrowed(tag) };
    let mut candidate = tag.as_ref();
    loop {
        if let Some(index) = CATALOGS
            .iter()
            .position(|locale| {
                locale.tag.eq_ignore_ascii_case(candidate)
                    || locale.aliases.iter().any(|alias| alias.eq_ignore_ascii_case(candidate))
            })
        {
            return Some(index);
        }
        (candidate, _) = candidate.rsplit_once('-')?;
    }
}

pub fn languages() -> impl Iterator<Item = (&'static str, &'static str)> {
    CATALOGS.iter().map(|locale| (locale.tag, locale.name))
}

pub fn language_tag(tag: &str) -> Option<&'static str> {
    find_index(tag).map(|idx| CATALOGS[idx].tag)
}

pub fn language_name(tag: &str) -> Option<&'static str> {
    find_index(tag).map(|idx| CATALOGS[idx].name)
}

fn select_index<T: AsRef<str>>(
    explicit: Option<&str>,
    env: Option<&str>,
    system: impl IntoIterator<Item = T>,
) -> usize {
    fn non_empty(s: Option<&str>) -> Option<&str> {
        s.map(str::trim).filter(|tag| !tag.is_empty())
    }
    let idx = match non_empty(explicit).or_else(|| non_empty(env)) {
        Some(tag) if !tag.eq_ignore_ascii_case("auto") && !tag.eq_ignore_ascii_case("system") => find_index(tag),
        _ => system.into_iter().find_map(|tag| find_index(tag.as_ref())),
    };
    idx.unwrap_or(ENGLISH)
}

pub fn initialize(explicit: Option<&str>) {
    let specified = explicit.map(str::trim).filter(|tag| !tag.is_empty());
    let env = specified.is_none().then(|| std::env::var(LANGUAGE).ok()).flatten();
    let system = std::iter::once_with(system_languages).flatten();
    let idx = select_index(specified, env.as_deref(), system);
    SELECTED.store(idx, Ordering::Release);
}

/// Switches the active language at runtime (for example from the F10 settings menu).
/// Passing `None`, `"auto"`, or `"system"` falls back to the OS language.
pub fn set_language(tag: Option<&str>) {
    let idx = match tag.map(str::trim).filter(|s| !s.is_empty()) {
        Some(t) if !t.eq_ignore_ascii_case("auto") && !t.eq_ignore_ascii_case("system") => {
            find_index(t).unwrap_or(ENGLISH)
        }
        _ => system_languages().into_iter().find_map(|t| find_index(&t)).unwrap_or(ENGLISH),
    };
    SELECTED.store(idx, Ordering::Release);
}

#[cfg(windows)]
fn system_languages() -> Vec<String> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserPreferredUILanguages(flags: u32, count: *mut u32, names: *mut u16, size: *mut u32) -> i32;
    }

    const MUI_LANGUAGE_NAME: u32 = 8;
    let (mut count, mut size) = (0, 0);
    // SAFETY: a null buffer queries the required count of UTF-16 units.
    if unsafe { GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, std::ptr::null_mut(), &mut size) } == 0 {
        return Vec::new();
    }
    let mut names = vec![0; size as usize];
    // SAFETY: the UTF-16 output buffer contains size units.
    if unsafe { GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, names.as_mut_ptr(), &mut size) } == 0 {
        return Vec::new();
    }
    names
        .split(|&unit| unit == 0)
        .take_while(|tag| !tag.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

#[cfg(not(windows))]
fn system_languages() -> Vec<String> {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .find_map(|key| std::env::var(key).ok().filter(|tag| !tag.is_empty()))
        .into_iter()
        .collect()
}

thread_local! {
    /// Whether this thread reads English whatever language is shown ([`in_english`]).
    static IN_ENGLISH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// What `f` gives with every text it asks for in English, on this thread alone.
/// The language shown stays as it is.
pub fn in_english<R>(f: impl FnOnce() -> R) -> R {
    struct Back(bool);
    impl Drop for Back {
        fn drop(&mut self) {
            IN_ENGLISH.set(self.0);
        }
    }
    let _back = Back(IN_ENGLISH.replace(true));
    f()
}

fn current_catalog() -> &'static Catalog {
    if IN_ENGLISH.get() {
        return &CATALOGS[ENGLISH];
    }
    let idx = SELECTED.load(Ordering::Acquire);
    if idx < CATALOGS.len() {
        &CATALOGS[idx]
    } else {
        &CATALOGS[ENGLISH]
    }
}

pub fn language() -> &'static str {
    current_catalog().tag
}

pub fn lookup(key: &str) -> Option<&'static str> {
    lookup_in(current_catalog(), key)
}

pub fn text(key: &str) -> &str {
    lookup(key).unwrap_or(key)
}

fn lookup_in(selected: &'static Catalog, key: &str) -> Option<&'static str> {
    selected.message(key).or_else(|| CATALOGS[ENGLISH].message(key))
}

fn format_template(mut message: &str, args: &[&dyn Display]) -> String {
    use std::fmt::Write;

    let mut out = String::with_capacity(message.len());
    while let Some((before, rest)) = message.split_once('{') {
        out.push_str(before);
        if let Some((index, after)) = rest.split_once('}')
            && let Ok(index) = index.parse::<usize>()
            && let Some(value) = args.get(index)
        {
            write!(out, "{value}").unwrap();
            message = after;
        } else {
            out.push('{');
            message = rest;
        }
    }
    out.push_str(message);
    out
}

/// The keys of sentences that the program puts together in English, for its log as well: [`said`] finds them by their English words.
const SAID: &str = "said.";

fn sentences(of: &'static Catalog) -> impl Iterator<Item = (&'static str, &'static str)> {
    let from = of.messages.partition_point(|(key, _)| *key < SAID);
    of.messages[from..].iter().copied().take_while(|(key, _)| key.starts_with(SAID))
}

/// A finished English text in the language shown, line by line. What no sentence of the language files fits stays as it is, and so does what stands in a
/// sentence's places unless that is a sentence of its own.
pub fn said(text: &str) -> String {
    said_in(current_catalog(), text)
}

/// The same for a text without places for anything: a whole sentence, or the text again.
pub fn said_whole(text: &'static str) -> &'static str {
    let shown = current_catalog();
    sentences(&CATALOGS[ENGLISH]).find(|(_, english)| *english == text).and_then(|(key, _)| shown.message(key)).unwrap_or(text)
}

fn said_in(shown: &'static Catalog, text: &str) -> String {
    if std::ptr::eq(shown, &CATALOGS[ENGLISH]) {
        return text.to_owned();
    }
    // (A tab parts a note's plain words from the others.)
    text.split_inclusive(['\n', '\t']).map(|part| sentence(shown, part, 3)).collect()
}

fn sentence(shown: &'static Catalog, text: &str, deep: usize) -> String {
    let plain = text.trim();
    if plain.is_empty() || deep == 0 {
        return text.to_owned();
    }
    // (Of several that fit the one that says the most itself: "it is not there" before "{0} is not there".)
    let fits = sentences(&CATALOGS[ENGLISH]).filter_map(|(key, english)| {
        let places = places_in(english, plain)?;
        Some((english.len() - "{0}".len() * places.len(), key, places))
    });
    let Some((_, key, places)) = fits.max_by_key(|(long, ..)| *long) else { return text.to_owned() };
    let Some(message) = shown.message(key) else { return text.to_owned() };
    let places: Vec<String> = places.into_iter().map(|place| sentence(shown, place, deep - 1)).collect();
    let args: Vec<&dyn Display> = places.iter().map(|place| place as &dyn Display).collect();
    text.replacen(plain, &format_template(message, &args), 1)
}

/// What stands in `text` at the places `{0}`, `{1}` ... of `template`, which has them in this order. None: it is another text.
fn places_in<'a>(template: &str, text: &'a str) -> Option<Vec<&'a str>> {
    let mut parts = Vec::new();
    let mut rest = template;
    for n in 0.. {
        let Some((before, after)) = rest.split_once(&format!("{{{n}}}")) else { break };
        parts.push(before);
        rest = after;
    }
    let Some((first, others)) = parts.split_first() else { return (template == text).then(Vec::new) };
    let mut left = text.strip_prefix(*first)?.strip_suffix(rest)?;
    let mut places = Vec::new();
    for part in others {
        let (place, after) = left.split_once(*part)?;
        places.push(place);
        left = after;
    }
    places.push(left);
    Some(places)
}

pub fn format(key: &str, args: &[&dyn Display]) -> String {
    format_template(text(key), args)
}

/// Terminal / overlay column width of a single Unicode scalar value:
/// 2 for CJK / full-width characters, 1 for ASCII and European Latin.
pub fn char_width(c: char) -> usize {
    let cp = c as u32;
    if matches!(
        cp,
        0x1100..=0x115F
            | 0x2E80..=0x303E
            | 0x3040..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE6F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x20000..=0x2FFFD
    ) {
        2
    } else {
        1
    }
}

/// Total overlay column width of `text`.
pub fn display_width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn tags_normalise_separators_encodings_aliases_and_subtags() {
        assert_eq!(language_tag("en"), Some("en"));
        assert_eq!(language_tag("en-GB"), Some("en"));
        assert_eq!(language_tag("en_US.UTF-8"), Some("en"));
        assert_eq!(language_tag("cs"), Some("cs"));
        assert_eq!(language_tag("cs-CZ"), Some("cs"));
        assert_eq!(language_tag("cs_CZ.UTF-8"), Some("cs"));
        assert_eq!(language_name("cs"), Some("Čeština"));
        assert_eq!(language_tag("de-AT"), Some("de"));
        assert_eq!(language_tag("fr-CA"), Some("fr"));
        assert_eq!(language_tag("es-ES"), Some("es"));
        assert_eq!(language_tag("es_MX.UTF-8"), Some("es"));
        assert_eq!(language_tag("pl-PL"), Some("pl"));
        assert_eq!(language_tag("pt"), Some("pt-BR"));
        assert_eq!(language_tag("pt-BR"), Some("pt-BR"));
        assert_eq!(language_tag("pt_BR.UTF-8"), Some("pt-BR"));
        assert_eq!(language_tag("ru"), Some("ru"));
        assert_eq!(language_tag("ru-RU"), Some("ru"));
        assert_eq!(language_tag("ru_RU.UTF-8"), Some("ru"));
        assert_eq!(language_tag("tr-TR"), Some("tr"));
        assert_eq!(language_tag("ZH_cn.UTF-8@Hans"), Some("zh-CN"));
        assert_eq!(language_tag("zh-Hant-TW"), Some("zh-TW"));
        assert_eq!(language_tag("zh-HK"), Some("zh-TW"));
        assert_eq!(language_tag("  zh-CN  "), Some("zh-CN"));
        assert_eq!(language_tag(""), None);
        assert_eq!(language_tag("xx-YY"), None);
    }

    #[test]
    fn explicit_overrides_environment_and_system_while_auto_uses_system() {
        let tag = |idx: usize| CATALOGS[idx].tag;

        assert_eq!(tag(select_index(Some("en"), Some("zh-CN"), ["zh-CN"])), "en");
        assert_eq!(tag(select_index(Some("   "), Some("zh-CN"), ["en"])), "zh-CN");
        assert_eq!(
            tag(select_index(Some("auto"), Some("en"), ["xx_YY.UTF-8", "zh_CN.UTF-8"])),
            "zh-CN"
        );
        assert_eq!(tag(select_index(None, Some("SYSTEM"), ["de-DE"])), "de");
        assert_eq!(tag(select_index(None, None, ["cs-CZ", "en-US"])), "cs");
        // An unknown explicit tag falls back to English rather than picking a different language.
        assert_eq!(tag(select_index(Some("xx-YY"), Some("zh-CN"), ["zh-CN"])), "en");
    }

    #[test]
    fn a_finished_sentence_is_taken_apart() {
        assert_eq!(places_in("Off: {0}.", "Off: no card."), Some(vec!["no card"]));
        assert_eq!(places_in("{0} ({1})", "It rests (why)"), Some(vec!["It rests", "why"]));
        assert_eq!(places_in("At most {0} frames, {1} with them", "At most 48 frames, 96 with them"), Some(vec!["48", "96"]));
        assert_eq!((places_in("Back", "Back"), places_in("Back", "Back.")), (Some(vec![]), None));
        // (The end may not be taken out of the beginning.)
        assert_eq!(places_in("on{0}on", "on"), None);
    }

    /// Each sentence comes back whole in every language with what stood in its places, and no two are the same in English.
    #[test]
    fn what_the_program_says_is_said_in_every_language() {
        let english: Vec<_> = sentences(&CATALOGS[ENGLISH]).collect();
        let different: BTreeSet<_> = english.iter().map(|(_, text)| text).collect();
        assert_eq!(different.len(), english.len());
        for shown in CATALOGS.iter().filter(|shown| shown.tag != "en") {
            assert_eq!(sentences(shown).count(), english.len(), "{}", shown.tag);
            for (key, template) in &english {
                let marks: Vec<String> = (0..placeholders(template).len()).map(|n| format!("<{n}>")).collect();
                let args: Vec<&dyn Display> = marks.iter().map(|mark| mark as &dyn Display).collect();
                let says = said_in(shown, &format_template(template, &args));
                assert_eq!(says, format_template(shown.message(key).unwrap(), &args), "{}: {key}", shown.tag);
                assert!(marks.iter().all(|mark| says.contains(mark.as_str())), "{}: {key}: {says}", shown.tag);
            }
        }
        // English stays as it is, and so does what nobody knows.
        assert_eq!(said_in(&CATALOGS[ENGLISH], "Off: x."), "Off: x.");
        assert_eq!(said_in(&CATALOGS[find_index("de").unwrap()], "!\tno such sentence\nat all"), "!\tno such sentence\nat all");
    }

    #[test]
    fn templates_replace_numbered_arguments_and_keep_other_braces_literal() {
        assert_eq!(
            format_template("{1} of {0} ({0} again)", &[&"two", &1]),
            "1 of two (two again)"
        );
        assert_eq!(
            format_template("missing {2}, named {name}, trailing {", &[&"a"]),
            "missing {2}, named {name}, trailing {"
        );
    }

    /// The row "Load more shaders at the start" is there in every language, called a beta, and has no number but the memory it wants.
    #[test]
    fn more_shaders_at_the_start_are_said_in_every_language() {
        const BETA: [&str; 5] = ["beta", "bêta", "бета", "测试版", "測試版"];
        let english = &CATALOGS[ENGLISH];
        for locale in CATALOGS {
            for what in ["label", "about"] {
                let key = format!("look.start.more_shaders.{what}");
                let text = locale.message(&key).unwrap_or_else(|| panic!("{}: no {key}", locale.tag));
                assert!(locale.tag == english.tag || english.message(&key) != Some(text), "{}: {key} is the English one", locale.tag);
                assert!(what != "label" || BETA.iter().any(|word| text.to_lowercase().contains(word)), "{}: {text}", locale.tag);
                assert!(text.replace("16", "").chars().all(|c| !c.is_ascii_digit()) && !text.to_lowercase().contains("fps"), "{}: {text}", locale.tag);
            }
        }
    }

    #[test]
    fn display_width_counts_cjk_double_and_latin_single() {
        assert_eq!(display_width("Settings"), 8);
        assert_eq!(display_width("Français / Türkçe / Łódź"), 24);
        assert_eq!(display_width("设置 Settings"), 13);
        assert_eq!(display_width("繁體中文"), 8);
    }

    #[test]
    fn english_is_read_on_request_and_the_language_shown_comes_back() {
        let shown = language();
        let key = "look.search.hint";
        let (tag, hint) = in_english(|| (in_english(language), text(key).to_owned()));
        assert_eq!(tag, "en");
        assert_eq!(Some(hint.as_str()), CATALOGS[ENGLISH].message(key));
        assert_eq!(language(), shown);
    }

    fn placeholders(text: &str) -> BTreeSet<&str> {
        let mut set = BTreeSet::new();
        let mut rest = text;
        while let Some((_, after_open)) = rest.split_once('{') {
            if let Some((token, after_close)) = after_open.split_once('}') {
                set.insert(token);
                rest = after_close;
            } else {
                break;
            }
        }
        set
    }

    /// The row "Shorter shader waits" is there in every language, called a beta, and promises no number.
    #[test]
    fn shorter_shader_waits_are_said_in_every_language() {
        const BETA: [&str; 5] = ["beta", "bêta", "бета", "测试版", "測試版"];
        let english = &CATALOGS[ENGLISH];
        for locale in CATALOGS {
            for what in ["label", "about", "card"] {
                let key = format!("look.start.shorter_waits.{what}");
                let text = locale.message(&key).unwrap_or_else(|| panic!("{}: no {key}", locale.tag));
                assert!(locale.tag == english.tag || english.message(&key) != Some(text), "{}: {key} is the English one", locale.tag);
                assert!(what != "label" || BETA.iter().any(|word| text.to_lowercase().contains(word)), "{}: {text}", locale.tag);
                assert!(!text.contains(|c: char| c.is_ascii_digit()) && !text.to_lowercase().contains("fps"), "{}: {text}", locale.tag);
            }
        }
    }

    /// The betas that are on by themselves have a second text for where that is so, in every language, with the same numbers as the first.
    #[test]
    fn what_is_on_by_itself_is_said_in_every_language() {
        const BETA: [&str; 5] = ["beta", "bêta", "бета", "测试版", "測試版"];
        let english = &CATALOGS[ENGLISH];
        let digits = |text: &str| text.chars().filter(char::is_ascii_digit).collect::<String>();
        for locale in CATALOGS {
            let of = |key: &str| {
                let text = locale.message(key).unwrap_or_else(|| panic!("{}: no {key}", locale.tag));
                assert!(locale.tag == english.tag || english.message(key) != Some(text), "{}: {key} is the English one", locale.tag);
                text
            };
            for row in ["more_shaders", "faster_rays", "shorter_waits", "light_halves", "rayless_light"] {
                let (off, on) = (of(&format!("look.start.{row}.about")), of(&format!("look.start.{row}_here.about")));
                assert!(off != on && digits(off) == digits(on), "{}: {row}: {on}", locale.tag);
            }
            let (label, about) = (of("look.start.light_halves.label"), of("look.start.light_halves.about"));
            assert!(BETA.iter().any(|word| label.to_lowercase().contains(word)), "{}: {label}", locale.tag);
            assert!([label, about].iter().all(|text| digits(text).is_empty() && !text.to_lowercase().contains("fps")), "{}: {about}", locale.tag);
        }
    }

    /// The row that lets rays rest says in every language what it is, what becomes of it beside Ray Reconstruction, and promises no number.
    #[test]
    fn more_fps_with_ray_tracing_is_said_in_every_language() {
        const RECONSTRUCTION: [&str; 3] = ["Ray Reconstruction", "光线重建", "光線重建"];
        const BETA: [&str; 5] = ["beta", "bêta", "бета", "测试版", "測試版"];
        let english = &CATALOGS[ENGLISH];
        for locale in CATALOGS {
            let of = |what: &str| {
                let key = format!("look.start.rt_faster.{what}");
                let text = locale.message(&key).unwrap_or_else(|| panic!("{}: no {key}", locale.tag));
                assert!(locale.tag == english.tag || english.message(&key) != Some(text), "{}: {key} is the English one", locale.tag);
                assert!(!text.contains(|c: char| c.is_ascii_digit()), "{}: {key} has a number", locale.tag);
                text
            };
            let (label, about) = (of("label").to_lowercase(), of("about"));
            assert!(BETA.iter().any(|word| label.contains(word)), "{}: {label}", locale.tag);
            assert!(RECONSTRUCTION.iter().any(|name| about.contains(name)), "{}: {about}", locale.tag);
        }
    }

    /// The row for cards that run full says in every language for which cards it is, that it is a trial, and promises no number.
    #[test]
    fn the_mode_for_full_cards_is_said_in_every_language() {
        const BETA: [&str; 5] = ["beta", "bêta", "бета", "测试版", "測試版"];
        let english = &CATALOGS[ENGLISH];
        for locale in CATALOGS {
            let of = |what: &str| {
                let key = format!("look.start.eight_gb.{what}");
                let text = locale.message(&key).unwrap_or_else(|| panic!("{}: no {key}", locale.tag));
                assert!(locale.tag == english.tag || english.message(&key) != Some(text), "{}: {key} is the English one", locale.tag);
                text
            };
            let numbers = |text: &str| text.split(|c: char| !c.is_ascii_digit()).filter(|n| !n.is_empty()).map(str::to_owned).collect::<Vec<_>>();
            let (label, about) = (of("label").to_lowercase(), of("about"));
            assert!(BETA.iter().any(|word| label.contains(word)) && numbers(&label) == ["8"], "{}: {label}", locale.tag);
            assert!(numbers(about) == ["8", "12"] && !about.contains('%') && !about.to_lowercase().contains("fps"), "{}: {about}", locale.tag);
        }
    }

    /// The row "Faster ray tracing on NVIDIA" is there in every language, called a beta, and says what takes from its gain. Its one number is the frame rate
    /// under which it does little.
    #[test]
    fn faster_ray_tracing_is_said_in_every_language() {
        const RECONSTRUCTION: [&str; 3] = ["Ray Reconstruction", "光线重建", "光線重建"];
        const BETA: [&str; 5] = ["beta", "bêta", "бета", "测试版", "測試版"];
        let english = &CATALOGS[ENGLISH];
        for locale in CATALOGS {
            let of = |what: &str| {
                let key = format!("look.start.faster_rays.{what}");
                let text = locale.message(&key).unwrap_or_else(|| panic!("{}: no {key}", locale.tag));
                assert!(locale.tag == english.tag || english.message(&key) != Some(text), "{}: {key} is the English one", locale.tag);
                text
            };
            let (label, about, card) = (of("label"), of("about"), of("card"));
            assert!(BETA.iter().any(|word| label.to_lowercase().contains(word)), "{}: {label}", locale.tag);
            assert!([label, card].iter().all(|text| text.contains("NVIDIA") && !text.contains(|c: char| c.is_ascii_digit())), "{}: {label}: {card}", locale.tag);
            assert!(RECONSTRUCTION.iter().any(|name| about.contains(name)), "{}: {about}", locale.tag);
            assert!(about.matches("40").count() == 1 && !about.replace("40", "").contains(|c: char| c.is_ascii_digit()), "{}: {about}", locale.tag);
        }
    }

    /// The row "Leaner drawing of objects on NVIDIA" is there in every language, called a beta, names NVIDIA, and promises no number.
    #[test]
    fn leaner_objects_is_said_in_every_language() {
        const BETA: [&str; 5] = ["beta", "bêta", "бета", "测试版", "測試版"];
        let english = &CATALOGS[ENGLISH];
        for locale in CATALOGS {
            let of = |what: &str| {
                let key = format!("look.start.leaner_objects.{what}");
                let text = locale.message(&key).unwrap_or_else(|| panic!("{}: no {key}", locale.tag));
                assert!(locale.tag == english.tag || english.message(&key) != Some(text), "{}: {key} is the English one", locale.tag);
                text
            };
            let (label, about) = (of("label"), of("about"));
            assert!(BETA.iter().any(|word| label.to_lowercase().contains(word)), "{}: {label}", locale.tag);
            assert!(label.contains("NVIDIA") && !label.contains(|c: char| c.is_ascii_digit()), "{}: {label}", locale.tag);
            assert!(!about.contains(|c: char| c.is_ascii_digit()) && !about.to_lowercase().contains("fps"), "{}: {about}", locale.tag);
        }
    }

    /// The row of the second queue says in every language that it is a beta, and promises no number.
    #[test]
    fn light_beside_drawing_is_called_a_beta_in_every_language() {
        const BETA: [&str; 5] = ["beta", "bêta", "бета", "测试版", "測試版"];
        let english = &CATALOGS[ENGLISH];
        for locale in CATALOGS {
            let of = |key: &str| {
                let text = locale.message(key).unwrap_or_else(|| panic!("{}: no {key}", locale.tag));
                assert!(locale.tag == english.tag || english.message(key) != Some(text), "{}: {key} is the English one", locale.tag);
                text
            };
            // (Where it is off by itself, and where it is on by itself.)
            let both = [of("look.start.second_queue.about"), of("look.start.second_queue_here.about")];
            assert_ne!(both[0], both[1], "{}", locale.tag);
            for about in both {
                assert!(BETA.iter().any(|word| about.to_lowercase().starts_with(word)), "{}: {about}", locale.tag);
                assert!(!about.contains(|c: char| c.is_ascii_digit()), "{}: a number", locale.tag);
            }
            assert!(of("look.start.second_queue.left_out").contains("F1"), "{}: where it is turned on again", locale.tag);
        }
    }

    #[test]
    fn every_catalog_is_sorted_unique_complete_and_keeps_english_placeholders() {
        let english = &CATALOGS[ENGLISH];
        assert_eq!(CATALOGS.len(), 12, "expected 12 bundled languages");
        let mut seen_names = Vec::<&str>::new();
        for locale in CATALOGS {
            for id in std::iter::once(locale.tag).chain(locale.aliases.iter().copied()) {
                assert!(
                    !seen_names.iter().any(|prev| prev.eq_ignore_ascii_case(id)),
                    "duplicate locale tag or alias {id:?}"
                );
                seen_names.push(id);
            }
            for pair in locale.messages.windows(2) {
                assert!(
                    pair[0].0 < pair[1].0,
                    "{}: unsorted keys {:?} >= {:?}",
                    locale.tag,
                    pair[0].0,
                    pair[1].0
                );
            }
            assert_eq!(
                locale.messages.len(),
                english.messages.len(),
                "{}: must translate every English key (got {} of {})",
                locale.tag,
                locale.messages.len(),
                english.messages.len()
            );
            for &(key, translated) in locale.messages {
                let base = english
                    .message(key)
                    .unwrap_or_else(|| panic!("{}: key {key:?} missing in English", locale.tag));
                assert_eq!(
                    placeholders(translated),
                    placeholders(base),
                    "{}: placeholder mismatch on {key:?}",
                    locale.tag
                );
            }
        }
    }
}
