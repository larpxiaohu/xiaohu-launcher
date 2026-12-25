//! On/off switches, and variables that take one of a few words, read from
//! the environment.
//!
//! The switch words: `1`, `on`, `true` and `yes` turn a switch on; `0`,
//! `off`, `false`, `no` and an empty value turn it off. Any other value turns
//! the switch on, with a warning -- except a value that is not text at all,
//! which reads as off with a warning rather than being lossily decoded into
//! an unknown word (a lossy decode can only substitute U+FFFD, so it could
//! never decode into an on word; it only flipped non-text off values on).
//! A switch whose unset value is its reader's default ([`asked`]) keeps that
//! default for an empty value, and for any other value or one that is not
//! text (those two with a warning). A word variable ([`word`]) takes one of
//! the words its reader lists. All ignore case, and surrounding whitespace,
//! which cmd keeps: `set XIAOHU_X=0 && ...` stores `"0 "`. A switch also
//! ignores one pair of surrounding double quotes (`set XIAOHU_X="0"` stores
//! `"0"`), as the config paths in [`crate::config`] do.

use std::ffi::OsStr;

/// Enable an opt-in switch only for a recognized affirmative word.
pub fn opt_in(name: &str) -> bool {
    matches!(said(std::env::var_os(name).as_deref()), Said::On)
}

/// An explicit feature setting takes precedence, including an off or invalid word.
pub fn prewarm_opt_in(name: &str) -> bool {
    prewarm_opt_in_with(name, |key| std::env::var_os(key))
}

fn prewarm_opt_in_with(name: &str, lookup: impl Fn(&str) -> Option<std::ffi::OsString>) -> bool {
    let value = lookup(name).or_else(|| lookup("XIAOHU_PREWARM_ALL"));
    matches!(said(value.as_deref()), Said::On)
}

/// Read the switch `name` from the environment: off when unset or an off
/// word, on for an on word, and on with a warning for any other value. Each
/// call reads the variable again and warns again, so a caller that needs a
/// fixed answer caches it.
pub fn on(name: &str) -> bool {
    value_on(name, std::env::var_os(name).as_deref())
}

/// Read a default-on switch from a value already read: on when unset, off for
/// `0`/`off`/`false`/`no`/empty (after trimming and stripping one pair of double
/// quotes), on for `1`/`on`/`true`/`yes`, on with a warning for unknown text,
/// and off with a warning for non-Unicode text.
pub fn default_on_value(name: &str, value: Option<&OsStr>) -> bool {
    match said(value) {
        Said::Unset | Said::On => true,
        Said::Off => false,
        Said::Unknown(value) => {
            tracing::warn!("{name}: {value:?} is not a switch word, read as on; use 1 or 0");
            true
        }
        Said::NonUtf8(value) => {
            tracing::warn!("{name}: {value:?} is not Unicode text, read as off; use 1 or 0");
            false
        }
    }
}

/// Read a switch from a value already read, as [`on`] does; `name` is only
/// for the warning. For a reader that keeps its own value parser (for
/// example a `controls.ini` switch), so such a value takes the same
/// on/off/unknown policy as an environment variable instead of a second
/// local one.
pub fn value_on(name: &str, value: Option<&OsStr>) -> bool {
    match said(value) {
        Said::Unset | Said::Off => false,
        Said::On => true,
        Said::Unknown(value) => {
            tracing::warn!("{name}: {value:?} is not a switch word, read as on; use 1 or 0");
            true
        }
        Said::NonUtf8(value) => {
            tracing::warn!("{name}: {value:?} is not Unicode text, read as off; use 1 or 0");
            false
        }
    }
}

/// Whether `value` has content left once surrounding whitespace and one pair
/// of surrounding double quotes are removed (or is non-Unicode text).
fn is_non_blank(value: &OsStr) -> bool {
    value.to_str().is_none_or(|s| !unquoted_once(s).is_empty())
}

/// Read the switch `primary`, falling back to `alias` when `primary` is unset
/// or empty, using the shared switch words ([`on`]).
pub fn on_either(primary: &str, alias: &str) -> bool {
    on_either_in(
        primary,
        std::env::var_os(primary).as_deref(),
        alias,
        std::env::var_os(alias).as_deref(),
    )
}

/// [`on_either`] of values already read; `primary` and `alias` are only for
/// warnings.
pub fn on_either_in(
    primary: &str,
    primary_value: Option<&OsStr>,
    alias: &str,
    alias_value: Option<&OsStr>,
) -> bool {
    if let Some(value) = primary_value.filter(|v| is_non_blank(v)) {
        value_on(primary, Some(value))
    } else if let Some(value) = alias_value.filter(|v| is_non_blank(v)) {
        value_on(alias, Some(value))
    } else {
        false
    }
}

/// Read a switch whose unset value has a default of the caller's (a
/// three-state switch): `Some(true)` for an on word, `Some(false)` for an
/// off word, `None` when unset or empty (a value blanked to clear it), and
/// `None` with a warning for any other value or one that is not text.
pub fn asked(name: &str) -> Option<bool> {
    asked_in(name, std::env::var_os(name).as_deref())
}

/// [`asked`] of a value already read; `name` is only for the warning.
pub fn asked_in(name: &str, value: Option<&OsStr>) -> Option<bool> {
    if value
        .and_then(OsStr::to_str)
        .is_some_and(|v| unquoted_once(v).is_empty())
    {
        return None;
    }
    match said(value) {
        Said::Unset => None,
        Said::Off => Some(false),
        Said::On => Some(true),
        Said::Unknown(value) => {
            tracing::warn!(
                "{name}: {value:?} is not a switch word, its default is kept; use 1 or 0"
            );
            None
        }
        Said::NonUtf8(value) => {
            tracing::warn!(
                "{name}: {value:?} is not Unicode text, its default is kept; use 1 or 0"
            );
            None
        }
    }
}

/// Read the three-state switch `primary`, falling back to `alias` when
/// `primary` is unset or empty, using the shared switch words ([`asked`]).
pub fn asked_either(primary: &str, alias: &str) -> Option<bool> {
    asked_either_in(
        primary,
        std::env::var_os(primary).as_deref(),
        alias,
        std::env::var_os(alias).as_deref(),
    )
}

/// [`asked_either`] of values already read; `primary` and `alias` are only for
/// warnings.
pub fn asked_either_in(
    primary: &str,
    primary_value: Option<&OsStr>,
    alias: &str,
    alias_value: Option<&OsStr>,
) -> Option<bool> {
    if let Some(value) = primary_value.filter(|v| is_non_blank(v)) {
        asked_in(primary, Some(value))
    } else if let Some(value) = alias_value.filter(|v| is_non_blank(v)) {
        asked_in(alias, Some(value))
    } else {
        None
    }
}

/// True only for an explicit affirmative switch word. Invalid input is never logged.
pub fn explicit_on(value: Option<&OsStr>) -> bool {
    value.and_then(OsStr::to_str).is_some_and(|raw| on_off(unquoted_once(raw)) == Some(true))
}

/// Read a numeric switch from a value already read; `name` is only for the warning.
pub fn number_in<T: std::str::FromStr>(name: &str, value: Option<&OsStr>) -> Option<T> {
    let raw = value?;
    let Some(text) = raw.to_str() else {
        tracing::warn!("{name}: {raw:?} is not Unicode text, its default is kept");
        return None;
    };
    let trimmed = unquoted_once(text);
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.parse::<T>() {
        Ok(n) => Some(n),
        Err(_) => {
            tracing::warn!("{name}: {raw:?} is not a valid number, its default is kept");
            None
        }
    }
}

/// Read the word variable `name` from the environment: the one of `words`
/// it is set to, `None` when unset or empty, and `None` with a warning for
/// any other value (the caller decides what `None` means). Each call reads the variable again and warns again, so
/// a caller that needs a fixed answer caches it.
pub fn word<'a>(name: &str, words: &[&'a str]) -> Option<&'a str> {
    word_in(name, std::env::var_os(name).as_deref(), words)
}

/// Match a trimmed, case-insensitive word without warning. Use this when other
/// values are meaningful to the caller (for example, a path with a `0` sentinel).
pub fn match_word<'a>(value: &str, words: &[&'a str]) -> Option<&'a str> {
    let said = value.trim();
    if said.is_empty() {
        return None;
    }
    words
        .iter()
        .copied()
        .find(|word| word.eq_ignore_ascii_case(said))
}

/// Read a word variable from a value already read, as [`word`] does; `name`
/// is only for the warning. For a reader that keeps its own value parser.
pub fn word_in<'a>(name: &str, value: Option<&OsStr>, words: &[&'a str]) -> Option<&'a str> {
    let raw = value?;
    let lossy = raw.to_string_lossy();
    let said = lossy.trim();
    if said.is_empty() {
        return None;
    }
    let found = match_word(said, words);
    if found.is_none() {
        let list = words.join(", ");
        tracing::warn!("{name}: {raw:?} is none of {list}; ignored");
    }
    found
}

/// Read an opt-in switch that is enabled only by `word`. The usual off words
/// disable it; case and surrounding whitespace are ignored, and unknown
/// values are ignored with a warning.
pub fn exact_on(name: &str, word: &str) -> bool {
    exact_on_in(name, std::env::var_os(name).as_deref(), word)
}

fn exact_on_in(name: &str, value: Option<&OsStr>, word: &str) -> bool {
    let accepted = [word, "0", "off", "false", "no"];
    word_in(name, value, &accepted).is_some_and(|found| found.eq_ignore_ascii_case(word))
}

/// What a switch's raw value says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Said<'a> {
    Unset,
    Off,
    On,
    Unknown(&'a OsStr),
    /// The value is not text (`to_str` failed: invalid UTF-8, or on
    /// Windows unpaired surrogates). Kept apart from [`Said::Unknown`] so
    /// [`value_on`] can read it as off: a lossy decode of e.g. `0\xFF`
    /// (`"0\u{FFFD}"`) is no switch word either, and reading that as on
    /// flipped an off value on.
    NonUtf8(&'a OsStr),
}

/// One pair of surrounding double quotes gone, and the spaces inside them:
/// `set XIAOHU_X="0"` stores `"0"` (as the config paths do, in
/// [`crate::config`]). An unpaired quote is left alone.
fn unquoted_once(value: &str) -> &str {
    let value = value.trim();
    value
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .map_or(value, str::trim)
}

/// Classify a switch's raw value (see the module docs).
fn said(value: Option<&OsStr>) -> Said<'_> {
    let Some(value) = value else {
        return Said::Unset;
    };
    let Some(text) = value.to_str() else {
        return Said::NonUtf8(value);
    };
    let text = unquoted_once(text);
    match on_off(text) {
        Some(true) => Said::On,
        Some(false) => Said::Off,
        None if text.is_empty() => Said::Off,
        None => Said::Unknown(value),
    }
}

/// A switch value with surrounding whitespace and one pair of surrounding
/// double quotes gone, as the runtime switch reads it: `set XIAOHU_X="0"` stores `"0"`,
/// and the runtime switch reads that as `0`. For a per-frame reader that
/// must classify the same value the way [`value_on`] does, without warning
/// on every frame.
pub fn unquoted(text: &str) -> &str {
    unquoted_once(text)
}

/// What `text` says as a switch word, with no warning: `Some(true)` for an
/// on word, `Some(false)` for an off word, `None` for anything else (an
/// empty value included). For a reader whose variable takes other values
/// beside the switch words, as a list.
pub fn on_off(text: &str) -> Option<bool> {
    let text = text.trim();
    if ON_WORDS.iter().any(|word| text.eq_ignore_ascii_case(word)) {
        Some(true)
    } else if OFF_WORDS.iter().any(|word| text.eq_ignore_ascii_case(word)) {
        Some(false)
    } else {
        None
    }
}

/// The words that turn a switch on, and off (besides an empty value), in
/// lower case. The module docs above and the rows in
/// `docs/environment-variables.md` spell the words out too.
const ON_WORDS: [&str; 4] = ["1", "on", "true", "yes"];
/// See [`ON_WORDS`].
const OFF_WORDS: [&str; 4] = ["0", "off", "false", "no"];

#[cfg(test)]
mod tests {
    use super::{
        Said, asked_either_in, asked_in, exact_on_in, match_word, on_either_in, on_off, said,
        unquoted, value_on, word_in,
    };
    use std::ffi::OsStr;

    #[test]
    fn prewarm_bundle_respects_explicit_settings() {
        for (feature, bundle, enabled) in [
            (None, None, false),
            (None, Some("0"), false),
            (None, Some(" yes "), true),
            (None, Some("typo"), false),
            (Some("1"), Some("0"), true),
            (Some("0"), Some("1"), false),
            (Some(""), Some("1"), false),
            (Some("typo"), Some("1"), false),
        ] {
            let actual = super::prewarm_opt_in_with("feature", |name| match name {
                "feature" => feature.map(Into::into),
                "XIAOHU_PREWARM_ALL" => bundle.map(Into::into),
                _ => panic!("unexpected switch {name}"),
            });
            assert_eq!(actual, enabled, "feature={feature:?} bundle={bundle:?}");
        }
    }

    fn said_str(value: &str) -> Said<'_> {
        said(Some(OsStr::new(value)))
    }

    #[test]
    fn unset_is_unset() {
        assert_eq!(said(None), Said::Unset);
    }

    #[test]
    fn off_words() {
        for value in [
            "0", "", "off", "OFF", "false", "No", " 0", "0 ", "0\r", " off ",
        ] {
            assert_eq!(
                said_str(value),
                Said::Off,
                "{value:?} should be an off word"
            );
        }
    }

    #[test]
    fn on_words() {
        for value in ["1", "on", "yes", "TRUE", " 1 "] {
            assert_eq!(said_str(value), Said::On, "{value:?} should be an on word");
        }
    }

    #[test]
    fn other_values_are_unknown() {
        for value in ["2", "00", "offline", "disabled", "\"0", "0\"", "\""] {
            assert_eq!(
                said_str(value),
                Said::Unknown(OsStr::new(value)),
                "{value:?} should not be a switch word"
            );
        }
    }

    #[test]
    fn one_pair_of_surrounding_double_quotes_is_ignored() {
        // `set XIAOHU_X="0"` stores `"0"`; the quotes are not part of the word.
        for value in ["\"0\"", "\"off\"", " \"0\" ", "\" 0 \"", "\"\"", "\"NO\""] {
            assert_eq!(
                said_str(value),
                Said::Off,
                "{value:?} should be an off word once its quotes are gone"
            );
        }
        for value in ["\"1\"", "\"yes\"", " \"1\" "] {
            assert_eq!(
                said_str(value),
                Said::On,
                "{value:?} should be an on word once its quotes are gone"
            );
        }
        // Only one pair goes: a second pair is part of the value.
        assert_eq!(said_str("\"\"0\"\""), Said::Unknown(OsStr::new("\"\"0\"\"")));
        assert_eq!(said_str("\"garbage\""), Said::Unknown(OsStr::new("\"garbage\"")));
        assert!(
            !value_on("XIAOHU_TEST", Some(OsStr::new("\"0\""))),
            "\"0\" (quoted) reads as off, not as an unknown word read as on"
        );
    }

    #[cfg(unix)]
    #[test]
    fn on_reads_a_value_that_is_not_utf8_as_off() {
        use std::os::unix::ffi::OsStrExt;
        for bytes in [&b"0\xFF"[..], b"\xFF", b"0\xFF1"] {
            let value = OsStr::from_bytes(bytes);
            assert_eq!(
                said(Some(value)),
                Said::NonUtf8(value),
                "{bytes:?} is not text, so it is no switch word"
            );
            assert!(
                !value_on("XIAOHU_TEST", Some(value)),
                "{bytes:?} reads as off, not as an unknown word read as on"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn on_reads_a_value_that_is_not_utf16_text_as_off() {
        use std::os::windows::ffi::OsStringExt;
        // `0` with a lone surrogate in it, a lone surrogate alone, and
        // `0`, a lone surrogate, `1`.
        for wide in [&[0x30, 0xD800][..], &[0xD800][..], &[0x30, 0xD800, 0x31][..]] {
            let value = std::ffi::OsString::from_wide(wide);
            assert_eq!(
                said(Some(&value)),
                Said::NonUtf8(&value),
                "{wide:?} is not text, so it is no switch word"
            );
            assert!(
                !value_on("XIAOHU_TEST", Some(&value)),
                "{wide:?} reads as off, not as an unknown word read as on"
            );
        }
    }

    #[test]
    fn on_reads_unset_and_off_words_as_off_and_anything_else_as_on() {
        let on = |value: Option<&str>| value_on("XIAOHU_TEST", value.map(OsStr::new));
        assert!(!on(None), "unset");
        assert!(!on(Some("0")), "\"0\", the documented off");
        assert!(!on(Some("")), "empty");
        assert!(on(Some("1")), "\"1\"");
        assert!(on(Some("garbage")), "an unknown word reads as on");
    }

    /// One pair of surrounding quotes goes, spaces inside them included;
    /// an unpaired quote is left alone, and a second pair is kept.
    #[test]
    fn unquoted_strips_one_quote_pair() {
        assert_eq!(unquoted("\"0\""), "0");
        assert_eq!(unquoted(" \"on\" "), "on");
        assert_eq!(unquoted("\"\""), "");
        assert_eq!(unquoted("\" \""), "");
        assert_eq!(unquoted("\"0"), "\"0");
        assert_eq!(unquoted("0\""), "0\"");
        assert_eq!(unquoted("\"\"0\"\""), "\"0\"");
        assert_eq!(unquoted(" 0 "), "0");
    }

    #[test]
    fn exact_on_only_accepts_its_word_and_trims_cmd_padding() {
        let on = |value: Option<&str>| exact_on_in("XIAOHU_TEST", value.map(OsStr::new), "1");
        assert!(on(Some("1")));
        assert!(on(Some(" 1 ")));
        for value in [
            None,
            Some(""),
            Some("0 "),
            Some("off"),
            Some("false"),
            Some("true"),
            Some("yes"),
            Some("2"),
        ] {
            assert!(!on(value), "{value:?} must not enable an exact-word switch");
        }
    }

    #[cfg(unix)]
    #[test]
    fn exact_on_reads_a_value_that_is_not_utf8_as_off() {
        use std::os::unix::ffi::OsStrExt;
        let value = OsStr::from_bytes(b"1\xff");
        assert!(!exact_on_in("XIAOHU_TEST", Some(value), "1"));
    }

    #[cfg(windows)]
    #[test]
    fn exact_on_reads_a_value_that_is_not_utf16_text_as_off() {
        use std::os::windows::ffi::OsStringExt;
        // `1` with a lone surrogate in it.
        let value = std::ffi::OsString::from_wide(&[0x31, 0xD800]);
        assert!(!exact_on_in("XIAOHU_TEST", Some(&value), "1"));
    }

    const WORDS: &[&str] = &["fast", "title", "free"];

    fn word_str(value: &str) -> Option<&'static str> {
        word_in("XIAOHU_TEST", Some(OsStr::new(value)), WORDS)
    }

    #[test]
    fn match_word_trims_and_ignores_ascii_case_without_warning() {
        assert_eq!(match_word(" OFF ", &["0", "off"]), Some("off"));
        assert_eq!(match_word("FALSE", &["false", "no"]), Some("false"));
        assert_eq!(match_word(" 0 ", &["0"]), Some("0"));
        assert_eq!(match_word("C:\\logs", &["0"]), None);
        assert_eq!(match_word(" ", &["0"]), None);
    }

    #[test]
    fn word_unset_and_empty_are_none() {
        assert_eq!(word_in("XIAOHU_TEST", None, WORDS), None, "unset");
        for value in ["", " ", "\r\n"] {
            assert_eq!(word_str(value), None, "{value:?} reads as unset");
        }
    }

    #[test]
    fn word_finds_each_listed_word_whatever_its_case_and_padding() {
        for (value, word) in [
            ("fast", "fast"),
            ("title", "title"),
            ("free", "free"),
            ("FREE", "free"),
            ("FAST", "fast"),
            ("Title", "title"),
            (" free ", "free"),
            ("free\r", "free"),
        ] {
            assert_eq!(word_str(value), Some(word), "{value:?} should be {word:?}");
        }
    }

    #[test]
    fn word_reads_other_values_as_unset() {
        // `fre` and `freely` are near the word `free`; `1` is a switch word,
        // not one of these.
        for value in ["fre", "freely", "fast title", "\"free\"", "1", "0"] {
            assert_eq!(word_str(value), None, "{value:?} should not be a word");
        }
    }

    #[cfg(unix)]
    #[test]
    fn word_reads_a_value_that_is_not_utf8_as_unset() {
        use std::os::unix::ffi::OsStrExt;
        let value = OsStr::from_bytes(b"fre\xffe");
        assert_eq!(word_in("XIAOHU_TEST", Some(value), WORDS), None);
    }

    #[cfg(windows)]
    #[test]
    fn word_reads_a_value_that_is_not_utf16_text_as_unset() {
        use std::os::windows::ffi::OsStringExt;
        // `free` with a lone surrogate in it.
        let value = std::ffi::OsString::from_wide(&[0x66, 0x72, 0xD800, 0x65, 0x65]);
        assert_eq!(word_in("XIAOHU_TEST", Some(&value), WORDS), None);
    }

    #[test]
    fn word_with_no_words_reads_everything_as_unset() {
        assert_eq!(word_in("XIAOHU_TEST", Some(OsStr::new("fast")), &[]), None);
    }

    #[test]
    fn default_on_value_defaults_on_and_accepts_off_words() {
        assert!(super::default_on_value("XIAOHU_TEST", None));
        for v in ["1", "on", "ON", "true", "yes", " 1 ", "\"on\""] {
            assert!(
                super::default_on_value("XIAOHU_TEST", Some(OsStr::new(v))),
                "{v:?} should be on"
            );
        }
        for v in ["0", "off", "OFF", "false", "False", "no", "NO", " off ", "\"0\"", ""] {
            assert!(
                !super::default_on_value("XIAOHU_TEST", Some(OsStr::new(v))),
                "{v:?} should be off"
            );
        }
    }

    #[test]
    fn explicit_on_takes_the_on_words_alone_quoted_or_not() {
        let on = |v: &str| super::explicit_on(Some(OsStr::new(v)));
        assert!(!super::explicit_on(None));
        for v in ["1", " ON ", "true", "Yes", "\"1\"", " \"on\" "] {
            assert!(on(v), "{v:?}");
        }
        for v in ["", "0", "off", "\"0\"", "\"\"", "2", "maybe", "\"1"] {
            assert!(!on(v), "{v:?}");
        }
    }

    #[test]
    fn asked_reads_three_states() {
        let asked = |v: Option<&str>| asked_in("A_SWITCH", v.map(OsStr::new));
        assert_eq!(asked(None), None);
        assert_eq!(asked(Some(" ON ")), Some(true));
        assert_eq!(asked(Some("yes")), Some(true));
        assert_eq!(asked(Some("0 ")), Some(false));
        assert_eq!(asked(Some("")), None);
        assert_eq!(asked(Some("  ")), None);
        assert_eq!(asked(Some("maybe")), None);
        for on in super::ON_WORDS {
            assert_eq!(asked(Some(on)), Some(true), "{on:?}");
        }
        for off in super::OFF_WORDS {
            assert_eq!(asked(Some(off)), Some(false), "{off:?}");
        }
        assert_eq!(asked(Some("\"0\"")), Some(false));
        assert_eq!(asked(Some(" \"on\" ")), Some(true));
        assert_eq!(asked(Some("\"\"")), None);
        assert_eq!(asked(Some("\" \"")), None);
    }

    #[cfg(unix)]
    #[test]
    fn asked_keeps_the_default_for_a_value_that_is_not_utf8() {
        use std::os::unix::ffi::OsStrExt;
        for bytes in [&b"0\xFF"[..], b"\xFF", b"1\xFF"] {
            assert_eq!(
                asked_in("A_SWITCH", Some(OsStr::from_bytes(bytes))),
                None,
                "{bytes:?}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn asked_keeps_the_default_for_a_value_that_is_not_utf16_text() {
        use std::os::windows::ffi::OsStringExt;
        for wide in [&[0x30, 0xD800][..], &[0xD800][..], &[0x31, 0xD800][..]] {
            let value = std::ffi::OsString::from_wide(wide);
            assert_eq!(asked_in("A_SWITCH", Some(&value)), None, "{wide:?}");
        }
    }

    #[test]
    fn on_off_recognizes_only_switch_words() {
        for word in ["1", "on", "ON", "true", "yes", " yes "] {
            assert_eq!(on_off(word), Some(true), "{word:?}");
        }
        for word in ["0", "off", "OFF", "false", "no", " 0 "] {
            assert_eq!(on_off(word), Some(false), "{word:?}");
        }
        for word in ["", "  ", "maybe", "2"] {
            assert_eq!(on_off(word), None, "{word:?}");
        }
    }

    #[test]
    fn either_helpers_prefer_primary_and_fall_back_when_blank() {
        let on = |p: Option<&str>, a: Option<&str>| {
            on_either_in("PRIMARY", p.map(OsStr::new), "ALIAS", a.map(OsStr::new))
        };
        assert!(!on(None, None));
        assert!(on(Some("yes"), Some("0")));
        assert!(!on(Some("0"), Some("1")));
        assert!(!on(Some("\"0\""), Some("1")));
        assert!(on(None, Some("yes")));
        assert!(on(Some(""), Some("yes")));
        assert!(on(Some("\"\""), Some("1")));

        let asked = |p: Option<&str>, a: Option<&str>| {
            asked_either_in("PRIMARY", p.map(OsStr::new), "ALIAS", a.map(OsStr::new))
        };
        assert_eq!(asked(None, None), None);
        assert_eq!(asked(Some("1"), Some("0")), Some(true));
        assert_eq!(asked(Some("0"), Some("1")), Some(false));
        assert_eq!(asked(Some(""), Some("0")), Some(false));
        assert_eq!(asked(Some("maybe"), Some("0")), None);
        assert_eq!(asked(None, Some("\"off\"")), Some(false));
    }

    fn legacy_on_off(text: &str) -> Option<bool> {
        let word = text.trim().to_ascii_lowercase();
        if super::ON_WORDS.contains(&word.as_str()) {
            Some(true)
        } else if super::OFF_WORDS.contains(&word.as_str()) {
            Some(false)
        } else {
            None
        }
    }

    /// Manual microbenchmark; run with:
    /// `cargo test --release --offline --locked -p xiaohu-core --lib -- --ignored --nocapture bench_on_off_without_lowercase_allocation`
    #[test]
    #[ignore = "manual benchmark; see doc comment"]
    fn bench_on_off_without_lowercase_allocation() {
        use std::hint::black_box;
        use std::time::Instant;

        const INPUTS: [&str; 8] = [" TRUE ", "Off", "maybe", "1", "NO", "bad", " yes ", "0"];
        const ITERATIONS: usize = 1_000_000;
        const SAMPLES: usize = 9;
        let mut legacy = Vec::with_capacity(SAMPLES);
        let mut current = Vec::with_capacity(SAMPLES);
        for value in INPUTS {
            assert_eq!(on_off(value), legacy_on_off(value), "{value:?}");
        }

        for sample in 0..SAMPLES {
            if sample % 2 == 0 {
                let started = Instant::now();
                for i in 0..ITERATIONS {
                    black_box(legacy_on_off(black_box(INPUTS[i & 7])));
                }
                legacy.push(started.elapsed().as_nanos());
                let started = Instant::now();
                for i in 0..ITERATIONS {
                    black_box(on_off(black_box(INPUTS[i & 7])));
                }
                current.push(started.elapsed().as_nanos());
            } else {
                let started = Instant::now();
                for i in 0..ITERATIONS {
                    black_box(on_off(black_box(INPUTS[i & 7])));
                }
                current.push(started.elapsed().as_nanos());
                let started = Instant::now();
                for i in 0..ITERATIONS {
                    black_box(legacy_on_off(black_box(INPUTS[i & 7])));
                }
                legacy.push(started.elapsed().as_nanos());
            }
        }
        legacy.sort_unstable();
        current.sort_unstable();
        let old_ns = legacy[SAMPLES / 2] / ITERATIONS as u128;
        let new_ns = current[SAMPLES / 2] / ITERATIONS as u128;
        println!("switch::on_off: legacy={old_ns} ns/call, allocation-free={new_ns} ns/call, speedup={:.2}x", old_ns as f64 / new_ns.max(1) as f64);
    }
}
