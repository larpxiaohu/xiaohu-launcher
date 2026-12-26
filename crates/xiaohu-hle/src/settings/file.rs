//! Xiaohu settings persistence:
//! - `settings.ini` beside the title's saves (`[picture]`, `[untested]`, and
//!   `[xiaohu]`), preserved line-by-line so user comments remain intact.
//! - `victory-settings.txt` (`VICTORY_MENU_FILE` / `VICTORY_HOME` /
//!   `%LOCALAPPDATA%\victory\victory-settings.txt`), preserving all other
//!   `VICTORY_*` keys verbatim for full backwards compatibility with the
//!   Xiaohu launcher and existing user configs.

use std::path::PathBuf;

use xiaohu_game::settings::{Page, SETTINGS, Setting, When};

#[derive(Clone)]
pub(super) struct File {
    lines: Vec<String>,
    /// `false` when the on-disk file existed at startup but could not be read
    /// (e.g. locked by a scanner or another process), so later saves refuse to
    /// clobber the unread file with an empty in-memory copy.
    can_replace: bool,
}

/// One `key = value` line: its 1-based line number, key, and trimmed value
/// without inline comments.
pub(super) struct Entry<'a> {
    pub(super) line: usize,
    pub(super) key: &'a str,
    pub(super) value: &'a str,
}

/// A `key = value` line's value (the text after `=`) split into the value
/// and where its inline comment starts, if it has one.
///
/// As before, a `;` or `#` anywhere in a plain value starts a comment
/// (`x;note`, `x ; note`). A value in double quotes is read up to its
/// closing quote, so it can hold either: `"D:\My #1 games\cache" ; mine` is
/// the folder and a comment. The closing quote is the first quote followed
/// by spaces and then a comment, or, with none, the last quote followed only
/// by spaces; so a value may hold quotes itself (`""a" b"` is `"a" b`), and
/// a comment that holds or ends in a quote stays a comment (`"b" ; x"` is
/// `b`). A value with no such quote (`"a"junk`, `"no end`) is read the plain
/// way, whole up to its comment. The menu's save writes quotes itself when a
/// value needs them ([`written`]), and what it writes reads back, except a
/// value holding a quote then spaces and a `;` or `#`, which no line can
/// tell from a value and a comment (a Windows path holds no quote).
fn split_value(value: &str) -> (&str, Option<usize>) {
    let start = value.len() - value.trim_start().len();
    if let Some(rest) = value[start..].strip_prefix('"') {
        let mut quotes = rest.match_indices('"').map(|(at, _)| at);
        let end = quotes
            .clone()
            .find(|&at| rest[at + 1..].trim_start().starts_with([';', '#']))
            .or_else(|| quotes.next_back().filter(|&at| rest[at + 1..].trim().is_empty()));
        if let Some(end) = end {
            let after = start + 1 + end + 1;
            let comment = value[after..].find([';', '#']).map(|at| after + at);
            return (&rest[..end], comment);
        }
    }
    let comment = value.find([';', '#']);
    (value[..comment.unwrap_or(value.len())].trim(), comment)
}

/// `value` as the menu's save writes it: in double quotes when, written
/// plain, it would not read back as itself (a `;` or `#` in it, spaces at
/// either end, or a leading quote).
fn written(value: &str) -> std::borrow::Cow<'_, str> {
    if value.contains([';', '#']) || value.trim() != value || value.starts_with('"') {
        format!("\"{value}\"").into()
    } else {
        value.into()
    }
}

fn entry(line: &str) -> Option<(&str, &str)> {
    let t = line.trim();
    if t.is_empty() || t.starts_with([';', '#', '[']) {
        return None;
    }
    let (key, value) = t.split_once('=')?;
    Some((key.trim(), split_value(value).0))
}

/// `line` with the current choice in place of a value its option no longer
/// offers (`xiaohu_game::settings::RETIRED_VALUES`); none for any other line.
/// Everything else on the line stays as the player wrote it.
fn without_retired_value(line: &str) -> Option<String> {
    let (key, old) = entry(line)?;
    let new = xiaohu_game::settings::retired_value(key, old)?;
    let value_at = line.find('=')? + 1;
    let (head, value) = line.split_at(value_at);
    // The first place the value stands is the value: only spaces or a quote
    // come before it.
    Some(format!("{head}{}", value.replacen(old, new, 1)))
}

/// The lines of `text` that hold a value their option no longer offers:
/// 1-based number, key and that value.
pub(super) fn retired_values(text: &str) -> impl Iterator<Item = (usize, &str, &str)> {
    text.trim_start_matches('\u{FEFF}').lines().enumerate().filter_map(|(i, l)| {
        let (key, old) = entry(l)?;
        xiaohu_game::settings::retired_value(key, old).map(|_| (i + 1, key, old))
    })
}

/// A `key = value` line's inline comment, from its `;` or `#` on (what
/// [`entry`] leaves out of the value), trailing spaces left out.
fn inline_comment(line: &str) -> Option<&str> {
    let (_, value) = line.split_once('=')?;
    let at = split_value(value).1?;
    Some(value[at..].trim_end())
}

/// The ini section name for a `xiaohu_game::settings::Page`.
pub(super) fn section(page: Page) -> &'static str {
    match page {
        Page::Picture => "picture",
        Page::Untested => "untested",
    }
}

impl File {
    pub(super) fn parse(text: &str) -> File {
        File {
            lines: text
                .trim_start_matches('\u{FEFF}')
                .lines()
                .map(|l| match entry(l).and_then(|(k, _)| xiaohu_game::settings::renamed_key(k).map(|new| (k, new))) {
                    // An option's old key is read, and saved again, as its current one.
                    Some((old, new)) => l.replacen(old, new, 1),
                    None => without_retired_value(l).unwrap_or_else(|| l.to_owned()),
                })
                .collect(),
            can_replace: true,
        }
    }

    /// Empty in-memory file created when an existing `settings.ini` could not
    /// be read at startup (`can_replace = false` prevents wiping the unread file).
    pub(super) fn unloaded() -> File {
        File {
            lines: Vec::new(),
            can_replace: false,
        }
    }

    pub(super) fn can_replace(&self) -> bool {
        self.can_replace
    }

    pub(super) fn mark_saved(&mut self) {
        self.can_replace = true;
    }

    pub(super) fn strays(&self) -> impl Iterator<Item = usize> + '_ {
        self.lines.iter().enumerate().filter_map(|(i, l)| {
            let t = l.trim();
            let plain = t.is_empty()
                || t.starts_with([';', '#'])
                || (t.starts_with('[') && t.ends_with(']'));
            (!plain && entry(l).is_none()).then_some(i + 1)
        })
    }

    pub(super) fn entries(&self) -> impl Iterator<Item = Entry<'_>> {
        self.lines.iter().enumerate().filter_map(|(i, l)| {
            entry(l).map(|(key, value)| Entry {
                line: i + 1,
                key,
                value,
            })
        })
    }

    /// `key = value` in place of the key's last line; a key the file does
    /// not have goes at the end of its section, a section it does not have
    /// at the end of the file. The replaced line's inline comment stays
    /// after the new value.
    pub(super) fn set(&mut self, key: &str, value: &str, page: Page) {
        self.set_in_section(key, value, section(page));
    }

    /// Replaces `key`'s last line with `key = value`, or inserts it at the end
    /// of `[section_name]`.
    pub(super) fn set_in_section(&mut self, key: &str, value: &str, section_name: &str) {
        let line = format!("{key} = {}", written(value));
        if let Some(i) = self
            .lines
            .iter()
            .rposition(|l| entry(l).is_some_and(|(k, _)| k == key))
        {
            self.lines[i] = match inline_comment(&self.lines[i]) {
                Some(comment) => format!("{line} {comment}"),
                None => line,
            };
            return;
        }
        let header = format!("[{section_name}]");
        match self.lines.iter().position(|l| l.trim() == header) {
            Some(start) => {
                let end = self.lines[start + 1..]
                    .iter()
                    .position(|l| l.trim().starts_with('['))
                    .map_or(self.lines.len(), |n| start + 1 + n);
                let after = (start + 1..end)
                    .rev()
                    .find(|&i| entry(&self.lines[i]).is_some())
                    .unwrap_or(start);
                self.lines.insert(after + 1, line);
            }
            None => {
                self.lines.push(String::new());
                self.lines.push(header);
                self.lines.push(line);
            }
        }
    }

    pub(super) fn get(&self, key: &str) -> Option<&str> {
        self.lines
            .iter()
            .rev()
            .find_map(|l| entry(l).and_then(|(k, v)| (k == key).then_some(v)))
    }

    pub(super) fn remove(&mut self, key: &str) {
        self.lines
            .retain(|l| entry(l).is_none_or(|(k, _)| k != key));
    }

    pub(super) fn remove_where(&mut self, pred: impl Fn(&str) -> bool) {
        self.lines
            .retain(|l| entry(l).is_none_or(|(k, _)| !pred(k)));
    }

    pub(super) fn text(&self) -> String {
        let mut text = self.lines.join("\n");
        text.push('\n');
        text
    }
}

pub(super) fn values(setting: &Setting) -> String {
    if setting.slider().is_some()
        && let [first, .., last, none] = setting.choices
    {
        return format!("default, a whole number from {} to {}, {}", first.text, last.text, none.text);
    }
    let numbers: Vec<Option<i64>> = setting
        .choices
        .iter()
        .map(|c| c.text.parse::<i64>().ok().filter(|&n| n as f64 == c.value))
        .collect();
    let consecutive = numbers.len() > 4
        && numbers.iter().all(Option::is_some)
        && numbers
            .windows(2)
            .all(|w| w[1].unwrap() == w[0].unwrap() + 1);
    if consecutive {
        return format!(
            "default, {} to {}",
            setting.choices[0].text,
            setting.choices[setting.choices.len() - 1].text
        );
    }
    let mut out = String::from("default");
    for c in setting.choices {
        out.push_str(", ");
        out.push_str(c.text);
    }
    out
}

pub(super) fn when(when: When) -> String {
    match when {
        When::Now => "Takes effect at once.".into(),
        When::Reset => "Takes effect at once: the title makes its renderer's resources again.".into(),
        When::Start(why) => format!("Takes effect at the next start ({why})."),
    }
}

pub(super) fn when_localized(when: When) -> String {
    match when {
        When::Now => xiaohu_core::i18n::text("menu.effect.now").to_owned(),
        When::Reset => xiaohu_core::i18n::text("menu.effect.reset").to_owned(),
        When::Start(why) => xiaohu_core::i18n::format("menu.effect.start", &[&localize_start_reason(why)]),
    }
}

fn start_reason_key(why: &str) -> Option<&'static str> {
    let key = match why {
        "the title makes its window and back buffers at this size once, at start" => "setting.start_reason.resolution",
        "the swap chain's tearing flag is set once when the swap chain is made" => "setting.start_reason.vsync",
        "NVIDIA's frame-generation library is checked and patched once at start" => {
            "setting.start_reason.mfg_unlocker"
        }
        "host GPU upload buffers are chosen once at device startup" => "setting.start_reason.upload_buffers",
        "static samplers and pipelines are built with this setting at start" => "setting.start_reason.aniso_16",
        "the title takes the value while it runs, but draws with it only once its renderer's resources are made again" => {
            "setting.start_reason.rt_local_shadows"
        }
        "no hook of the condition of the settings manager's update" => "setting.start_reason.no_update_hook",
        "neither DLSS nor FSR is there, or no hook of the title's frame reset" => "setting.start_reason.no_upscaler_or_reset",
        "the weather cycle is patched once before the title runs" => "setting.start_reason.weather",
        "the title's camera controls are changed before it runs" => "setting.start_reason.camera_menu",
        super::STREAMLINE_MAKES_FRAMES => "setting.start_reason.streamline",
        _ => return None,
    };
    Some(key)
}

fn localize_start_reason(why: &str) -> &str {
    match start_reason_key(why) {
        Some(key) => xiaohu_core::i18n::text(key),
        None => why,
    }
}

pub(super) fn default_text() -> String {
    let mut out = format!(
        "; {} settings for this title: graphics settings, upscaler/frame-gen options,
; and Xiaohu overlay/controller/input preferences.
;
; `default` leaves the title's own value (or Xiaohu's built-in default). The in-game
; Xiaohu glass menu (F1 / F10) edits these live and syncs launcher options to
; victory-settings.txt while preserving comments. Environment variables (VICTORY_* / XIAOHU_*)
; take precedence over this file.
",
        xiaohu_core::version::brand()
    );
    for page in [Page::Picture, Page::Untested] {
        out.push('\n');
        match page {
            Page::Picture => out.push_str("; Settings whose effect was read in the title's code.\n"),
            Page::Untested => out.push_str(
                "; Untested: settings the title reads whose effect on this host is not known. Quality levels:\n\
                 ; low, medium, high, ultra.\n",
            ),
        }
        out.push_str(&format!("[{}]\n", section(page)));
        for s in SETTINGS.iter().filter(|s| s.page == page) {
            out.push('\n');
            out.push_str(&format!("; {}. {}\n", s.label, s.about));
            let mut tail = format!("Values: {}. {}", values(s), when(s.when));
            if let Some(var) = s.env {
                tail.push_str(&format!(" {var} wins over it."));
            }
            out.push_str(&format!("; {tail}\n"));
            out.push_str(&format!("{} = default\n", s.key));
        }
    }
    // The layer's own keys (`super::LAYER_KEYS`), not in the menu.
    out.push_str(
        "\n; Layer settings read at startup.\n\
         [layer]\n\
         \n\
         ; Pipeline cache folder. Where compiled pipelines (the driver's blobs) and the lists of the title's\n\
         ; pipelines are kept, in place of the `pipelines` folder of the cache. Put paths containing `;` or `#`\n\
         ; in double quotes (e.g. \"D:\\My #1 games\\pipelines\").\n\
         ; Values: default, a folder's path. Takes effect at the next start. XIAOHU_PIPELINE_CACHE_DIR wins over it.\n\
         pipeline_cache_dir = default\n\
         \n\
         ; Keep warmed graphics pipelines resident in system RAM. Enable only on PCs with 64 GB\n\
         ; or more of installed system RAM and sufficient commit headroom.\n\
         ; Values: default (off), off, on. Takes effect at the next start. XIAOHU_KEEP_GRAPHICS_PIPELINES wins.\n\
         keep_graphics_pipelines = default\n\
         \n\
         ; Worker threads for background shader/pipeline compilation (the build at the menu,\n\
         ; above all after an update). `low` compiles more slowly on fewer threads, for a cooler,\n\
         ; quieter machine; a number sets the count.\n\
         ; Values: default (by processors and memory), low, medium, high, max, or a number\n\
         ; (1 to 32). Takes effect at the next start. XIAOHU_PRELOAD_THREADS wins over it\n\
         ; (XIAOHU_PRELOAD_CPU when that is unset).\n\
         preload_threads = default\n",
    );
    out
}

/// Backwards-compatible `victory-settings.txt` reader & atomic writer.
pub(super) mod victory_txt {
    use std::sync::OnceLock;

    use super::PathBuf;

    /// Standard header line written at the top of `victory-settings.txt`.
    pub(crate) fn header() -> &'static str {
        static HEADER: OnceLock<String> = OnceLock::new();
        HEADER
            .get_or_init(|| {
                format!(
                    "# Saved by {} F1 settings menu; applied over play settings at start (empty = unset).",
                    xiaohu_core::version::brand()
                )
            })
            .as_str()
    }

    /// Locates `victory-settings.txt` (`VICTORY_MENU_FILE` ->
    /// `VICTORY_SETTINGS_FILE` -> `XIAOHU_SETTINGS_FILE` -> startup-loaded
    /// `victory-settings.txt` -> `VICTORY_HOME` ->
    /// `%LOCALAPPDATA%\victory\victory-settings.txt`).
    pub(crate) fn path() -> Option<PathBuf> {
        #[cfg(test)]
        {
            Some(xiaohu_core::test_home::require("victory-settings.txt").join("victory-settings.txt"))
        }
        #[cfg(not(test))]
        {
            let env_path = |name: &str| {
                std::env::var_os(name)
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
            };
            // `VICTORY_MENU_FILE` stays first: the launcher sets it so F1 saves
            // back to the exact settings file it launched from.
            env_path("VICTORY_MENU_FILE")
                .or_else(|| env_path("XIAOHU_SETTINGS_FILE"))
                .or_else(|| env_path("VICTORY_SETTINGS_FILE"))
                .or_else(xiaohu_core::config::loaded_settings_file)
                .or_else(|| env_path("XIAOHU_HOME").map(|home| home.join("victory-settings.txt")))
                .or_else(|| env_path("VICTORY_HOME").map(|home| home.join("victory-settings.txt")))
                .or_else(|| {
                    env_path("LOCALAPPDATA").map(|base| base.join("victory").join("victory-settings.txt"))
                })
        }
    }

    fn is_header_line(line: &str) -> bool {
        let t = line.trim();
        t == header()
            || t.starts_with("# Saved by Xiaohu ")
            || t.starts_with("# Saved by the F1 menu;")
    }

    /// Parses one `KEY=VALUE` line from `victory-settings.txt`.
    /// Returns `None` for blank lines, comments (`#` or `;`), or malformed lines.
    pub(crate) fn parse_kv(line: &str) -> Option<(&str, &str)> {
        let t = line.trim();
        if t.is_empty() || t.starts_with(['#', ';']) {
            return None;
        }
        let (k, v) = t.split_once('=')?;
        let k = k.trim();
        if k.is_empty()
            || !k
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return None;
        }
        Some((k, v.trim()))
    }

    /// Reads all `KEY=VALUE` pairs from `raw` (`victory-settings.txt` contents),
    /// accepting `VICTORY_*`, `XIAOHU_*`, and any other valid key.
    pub(crate) fn parse_all(raw: &str) -> Vec<(String, String)> {
        raw.strip_prefix('\u{FEFF}')
            .unwrap_or(raw)
            .lines()
            .filter_map(|line| {
                let (k, v) = parse_kv(line)?;
                Some((k.to_owned(), v.to_owned()))
            })
            .collect()
    }

    /// Whether this start read an older file (`%LOCALAPPDATA%\victory`) because
    /// the folder has none of its own: the first line written to the folder's
    /// hides that one, with all it holds, from the next start on. So the start
    /// writes none by itself then.
    pub(crate) fn an_older_one_counts() -> bool {
        path().is_some_and(|p| stands_in_for(&p, xiaohu_core::config::loaded_settings_file().as_deref()))
    }

    pub(crate) fn stands_in_for(p: &std::path::Path, loaded: Option<&std::path::Path>) -> bool {
        loaded.is_some_and(|loaded| loaded != p) && !p.exists()
    }

    /// Reads all `KEY=VALUE` pairs from `victory-settings.txt` if present
    /// (decoding UTF-16 BOM, UTF-8 BOM, and lossy ANSI comments safely).
    pub(crate) fn read_all() -> Vec<(String, String)> {
        let Some(p) = path() else { return Vec::new() };
        let Ok(raw) = xiaohu_core::config::read_settings_text(&p) else {
            return Vec::new();
        };
        parse_all(&raw)
    }

    /// Updates `updates` in `existing` (`victory-settings.txt` contents) while
    /// keeping every foreign key, blank line, and non-header comment verbatim
    /// in place. Each updated key is written once (at its last existing line,
    /// removing earlier duplicates, or appended if absent).
    pub(crate) fn update_text(existing: Option<&str>, updates: &[(&str, &str)]) -> String {
        let mut lines: Vec<String> = match existing {
            Some(raw) => raw
                .strip_prefix('\u{FEFF}')
                .unwrap_or(raw)
                .lines()
                .map(|l| l.trim_end_matches('\r').to_owned())
                .collect(),
            None => Vec::new(),
        };

        // Ensure a single standard header at line 0 while preserving all other comments in place.
        if let Some(first_hdr) = lines.iter().position(|l| is_header_line(l)) {
            lines[first_hdr] = header().to_owned();
            let mut idx = 0usize;
            lines.retain(|l| {
                let keep = idx == first_hdr || !is_header_line(l);
                idx += 1;
                keep
            });
        } else {
            lines.insert(0, header().to_owned());
        }

        for &(var, value) in updates {
            let formatted = format!("{var}={value}");
            let matches: Vec<usize> = lines
                .iter()
                .enumerate()
                .filter_map(|(i, l)| {
                    parse_kv(l)
                        .is_some_and(|(k, _)| k.eq_ignore_ascii_case(var))
                        .then_some(i)
                })
                .collect();
            if let Some(&last) = matches.last() {
                lines[last] = formatted;
                for &dup in matches[..matches.len() - 1].iter().rev() {
                    lines.remove(dup);
                }
            } else {
                lines.push(formatted);
            }
        }

        let mut text = String::new();
        for l in &lines {
            text.push_str(l);
            text.push_str("\r\n");
        }
        text
    }

    /// Removes only `keys` (case-insensitive) from `existing`, keeping every
    /// foreign/hand-added `KEY=VALUE` line, comment, and blank line in its
    /// original order. Where nothing remains except blank lines and the
    /// auto-generated header, the text is that header alone.
    pub(crate) fn remove_keys_text(existing: &str, keys: &[&str]) -> String {
        let lines: Vec<String> = existing
            .strip_prefix('\u{FEFF}')
            .unwrap_or(existing)
            .lines()
            .map(|l| l.trim_end_matches('\r').to_owned())
            .filter(|l| {
                let Some((k, _)) = parse_kv(l) else {
                    return true;
                };
                !keys.iter().any(|rm| k.eq_ignore_ascii_case(rm))
            })
            .collect();

        let has_user_content = lines
            .iter()
            .any(|l| !l.trim().is_empty() && !is_header_line(l));
        if !has_user_content {
            return format!("{}\r\n", header());
        }

        let mut text = String::new();
        for l in &lines {
            text.push_str(l);
            text.push_str("\r\n");
        }
        text
    }

    /// Whether `key` is a line of the controller: what its buttons do, its
    /// sticks, dead zones and vibration. The player's own work and no choice
    /// between settings, so "Reset to Defaults" leaves it (the controller page
    /// has a reset of its own), as the launcher's does (`Test-OwnSettingLine`).
    pub(crate) fn is_controller_line(key: &str) -> bool {
        ["XIAOHU_PAD_", "VICTORY_PAD_"]
            .iter()
            .any(|family| key.get(..family.len()).is_some_and(|start| start.eq_ignore_ascii_case(family)))
    }

    /// Whether `key` names the folder of the compiled pipelines: lost, every
    /// one of them would be built again.
    fn is_pipelines_folder_line(key: &str) -> bool {
        ["XIAOHU_PIPELINE_CACHE_DIR", "VICTORY_PIPELINE_CACHE_DIR"].iter().any(|name| key.eq_ignore_ascii_case(name))
    }

    /// Whether `key` is the language of the texts, which a reset leaves too.
    pub(crate) fn is_language_line(key: &str) -> bool {
        [xiaohu_core::i18n::LANGUAGE, "VICTORY_LANGUAGE"].iter().any(|name| key.eq_ignore_ascii_case(name))
    }

    /// What a reset of `keys` writes where the launcher's folder has no file yet
    /// and an `older` one counted: the header, the older file's controller lines
    /// and its folder of compiled pipelines, as the launcher's reset does
    /// (`Get-OwnSettingLines`), and its language unless that is among `keys`.
    pub(crate) fn own_text(older: &str, keys: &[&str]) -> String {
        let stays = |key: &str| {
            is_controller_line(key)
                || is_pipelines_folder_line(key)
                || (is_language_line(key) && !keys.iter().any(|k| k.eq_ignore_ascii_case(key)))
        };
        let mut text = format!("{}\r\n", header());
        for line in older.strip_prefix('\u{FEFF}').unwrap_or(older).lines() {
            if parse_kv(line).is_some_and(|(k, _)| stays(k)) {
                text.push_str(line.trim_end_matches('\r'));
                text.push_str("\r\n");
            }
        }
        text
    }

    fn read_existing_for_write(p: &std::path::Path) -> std::io::Result<Option<String>> {
        match xiaohu_core::config::read_settings_text(p) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn write_atomic_txt(p: &std::path::Path, text: &str) -> std::io::Result<()> {
        crate::settings::save_ini_with(p, text, |tmp, dst| std::fs::rename(tmp, dst))
    }

    /// Atomically updates one or more keys in `victory-settings.txt`,
    /// preserving all foreign keys and non-header comments in place.
    /// Decodes UTF-16 / ANSI-comment files safely and returns `Err` on any
    /// non-`NotFound` read error so an existing file is never wiped.
    pub(crate) fn update_many(updates: &[(&str, &str)]) -> std::io::Result<PathBuf> {
        let Some(p) = path() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "no folder for victory-settings.txt",
            ));
        };
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let existing = read_existing_for_write(&p)?;
        let text = update_text(existing.as_deref(), updates);
        write_atomic_txt(&p, &text)?;
        Ok(p)
    }

    /// Removes only F1-managed `keys` from `victory-settings.txt`, keeping
    /// every foreign/hand-added key and user comment in order. The file stays,
    /// its header alone if need be: without one in the launcher's folder the
    /// next start takes an older one (`%LOCALAPPDATA%\victory`), whose choices
    /// would be back. Where there is none yet and such an older one counted at
    /// this start, one is written for the same reason ([`own_text`]).
    pub(crate) fn remove_keys(keys: &[&str]) -> std::io::Result<Option<PathBuf>> {
        let Some(p) = path() else {
            return Ok(None);
        };
        let text = match read_existing_for_write(&p)? {
            Some(existing) => remove_keys_text(&existing, keys),
            None => {
                let Some(older) = xiaohu_core::config::loaded_settings_file().filter(|older| *older != p) else {
                    return Ok(None);
                };
                own_text(&read_existing_for_write(&older)?.unwrap_or_default(), keys)
            }
        };
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        write_atomic_txt(&p, &text)?;
        Ok(Some(p))
    }

    /// Updates a single key in `victory-settings.txt`, preserving every other
    /// key and comment in place.
    pub(crate) fn update(var: &str, value: &str) -> std::io::Result<PathBuf> {
        update_many(&[(var, value)])
    }

    /// Atomically updates `updates` in `victory-settings.txt` and clears (`""`)
    /// any alias in `clear_if_present` that already has a non-empty entry in
    /// the file (so e.g. a stale `XIAOHU_HW_RT=1` cannot shadow a newly saved
    /// `VICTORY_HW_RT=0`). Aliases absent from the file are not added.
    pub(crate) fn update_many_clearing_aliases(
        updates: &[(&str, &str)],
        clear_if_present: &[&str],
    ) -> std::io::Result<PathBuf> {
        let Some(p) = path() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "no folder for victory-settings.txt",
            ));
        };
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let existing = read_existing_for_write(&p)?;
        let mut all: Vec<(&str, &str)> = updates.to_vec();
        if let Some(ref raw) = existing {
            let parsed = parse_all(raw);
            for &alias in clear_if_present {
                if updates.iter().any(|(k, _)| k.eq_ignore_ascii_case(alias)) {
                    continue;
                }
                let has_non_empty = parsed
                    .iter()
                    .rev()
                    .find(|(k, _)| k.eq_ignore_ascii_case(alias))
                    .is_some_and(|(_, v)| !v.trim().is_empty());
                if has_non_empty {
                    all.push((alias, ""));
                }
            }
        }
        let text = update_text(existing.as_deref(), &all);
        write_atomic_txt(&p, &text)?;
        Ok(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_ultra_global_illumination_becomes_high_and_nothing_else_moves() {
        let text = "\u{FEFF}; ultra everywhere\n[untested]\nglobal_illumination_quality =  Ultra ; ultra looks best\nlighting_quality = ultra\nmy ultra note\nwater_quality = \"ultra\"\n";
        let file = File::parse(text);
        assert_eq!(file.get("global_illumination_quality"), Some("high"));
        assert_eq!(
            file.text(),
            "; ultra everywhere\n[untested]\nglobal_illumination_quality =  high ; ultra looks best\nlighting_quality = ultra\nmy ultra note\nwater_quality = \"ultra\"\n"
        );
        assert_eq!(
            super::retired_values(text).collect::<Vec<_>>(),
            [(3, "global_illumination_quality", "Ultra")]
        );
        // The number was a value too, quoted or not; what is read once stays read.
        for line in ["global_illumination_quality=3", "global_illumination_quality = \"ultra\" # x"] {
            let file = File::parse(line);
            assert_eq!(file.get("global_illumination_quality"), Some("high"), "{line}");
            assert_eq!(File::parse(&file.text()).text(), file.text());
            assert_eq!(super::retired_values(&file.text()).count(), 0);
        }
        for kept in ["global_illumination_quality = medium\n", "global_illumination_quality = default\n"] {
            assert_eq!(File::parse(kept).text(), kept);
        }
    }

    #[test]
    fn an_old_key_is_read_and_saved_as_the_current_one() {
        let mut file = File::parse("[untested]\ntex_lod_scale_buildings = 0.75 ; mine\nlod_scale = 2\n");
        let keys: Vec<(String, String)> = file.entries().map(|e| (e.key.to_owned(), e.value.to_owned())).collect();
        assert_eq!(keys[0], ("texture_distance_buildings".to_owned(), "0.75".to_owned()));
        assert_eq!(keys[1], ("object_detail_distance".to_owned(), "2".to_owned()));
        file.set("texture_distance_buildings", "1", Page::Untested);
        assert_eq!(
            file.text(),
            "[untested]\ntexture_distance_buildings = 1 ; mine\nobject_detail_distance = 2\n"
        );
    }

    #[test]
    fn a_value_changed_from_the_menu_keeps_its_lines_comment() {
        let mut file = File::parse("[picture]\nupscaler = fsr ; best on my card\nreflex = on # boost stutters\nsharpening = 0.5\n");
        file.set("upscaler", "dlss", Page::Picture);
        file.set("reflex", "off", Page::Picture);
        file.set("sharpening", "0.2", Page::Picture);
        assert_eq!(
            file.text(),
            "[picture]\nupscaler = dlss ; best on my card\nreflex = off # boost stutters\nsharpening = 0.2\n"
        );
        let entries: Vec<(&str, &str)> = file.entries().map(|e| (e.key, e.value)).collect();
        assert_eq!(entries, [("upscaler", "dlss"), ("reflex", "off"), ("sharpening", "0.2")]);
    }

    #[test]
    fn victory_txt_save_preserves_foreign_keys_comments_and_deduplicates_managed_keys() {
        let initial = "\u{FEFF}# Saved by Xiaohu v3.0 F1 settings menu; applied over play settings at start (empty = unset).\r\n\
            # Hand-tuned switches for boat benchmark\r\n\
            VICTORY_HW_RT=0\r\n\
            VICTORY_CUSTOM_TEST=42\r\n\
            XIAOHU_DISPLAY_MODE=borderless\r\n\
            VICTORY_HW_RT=0\r\n\
            XIAOHU_PIPELINE_WAIT_MS=8\r\n";

        let saved = victory_txt::update_text(
            Some(initial),
            &[("VICTORY_HW_RT", "1"), ("VICTORY_MENU_DLSS", "quality")],
        );

        assert!(!saved.starts_with('\u{FEFF}'), "must not write UTF-8 BOM");
        let lines: Vec<&str> = saved.split("\r\n").collect();
        assert_eq!(lines.last(), Some(&""), "must end with CRLF");
        assert_eq!(lines[0], victory_txt::header());
        assert!(lines[0].contains(xiaohu_core::VERSION));
        assert_eq!(lines[1], "# Hand-tuned switches for boat benchmark");
        assert_eq!(lines[2], "VICTORY_CUSTOM_TEST=42");
        assert_eq!(lines[3], "XIAOHU_DISPLAY_MODE=borderless");
        assert_eq!(lines[4], "VICTORY_HW_RT=1");
        assert_eq!(lines[5], "XIAOHU_PIPELINE_WAIT_MS=8");
        assert_eq!(lines[6], "VICTORY_MENU_DLSS=quality");
        assert_eq!(lines.len(), 8); // 7 lines + trailing empty after final CRLF

        // Verify parse_all reads both VICTORY_* and XIAOHU_* entries back.
        let parsed = victory_txt::parse_all(&saved);
        assert!(parsed.iter().any(|(k, v)| k == "VICTORY_CUSTOM_TEST" && v == "42"));
        assert!(parsed.iter().any(|(k, v)| k == "XIAOHU_PIPELINE_WAIT_MS" && v == "8"));
        assert!(parsed.iter().any(|(k, v)| k == "XIAOHU_DISPLAY_MODE" && v == "borderless"));
        assert_eq!(
            parsed.iter().filter(|(k, _)| k == "VICTORY_HW_RT").count(),
            1,
            "managed key must appear once"
        );
    }

    #[test]
    fn victory_txt_save_adds_header_once_and_keeps_comments_when_missing_header() {
        let initial = "# User note at top\nCUSTOM_SWITCH=yes\n";
        let saved = victory_txt::update_text(Some(initial), &[("VICTORY_MNK", "foxhound")]);
        assert_eq!(
            saved,
            format!(
                "{}\r\n# User note at top\r\nCUSTOM_SWITCH=yes\r\nVICTORY_MNK=foxhound\r\n",
                victory_txt::header()
            )
        );
    }

    #[test]
    #[should_panic(expected = "TestHome")]
    fn victory_txt_path_refuses_real_profile_without_test_home() {
        let _ = victory_txt::path();
    }

    #[test]
    fn victory_txt_update_writes_inside_test_home_only() {
        let home = xiaohu_core::test_home::TestHome::new("victory-txt");
        let written = victory_txt::update("VICTORY_TEST_KEY", "1").expect("write inside TestHome");
        assert_eq!(written, home.victory_settings());
        let text = std::fs::read_to_string(&written).unwrap();
        assert!(text.contains("VICTORY_TEST_KEY=1"), "{text:?}");
    }

    #[test]
    fn a_value_moved_from_untested_keeps_loading_and_is_not_duplicated() {
        let setting = SETTINGS
            .iter()
            .find(|s| s.key == "texture_upgrades_a_frame")
            .expect("the texture-upgrade setting");
        assert_eq!(setting.page, Page::Picture);
        let mut file = File::parse("[untested]\ntexture_upgrades_a_frame = 40 ; mine\n");
        let entries: Vec<(&str, &str)> = file.entries().map(|e| (e.key, e.value)).collect();
        assert_eq!(entries, [("texture_upgrades_a_frame", "40")]);
        file.set(setting.key, "20", setting.page);
        assert_eq!(
            file.text(),
            "[untested]\ntexture_upgrades_a_frame = 20 ; mine\n"
        );
        assert_eq!(
            file.entries().filter(|e| e.key == "texture_upgrades_a_frame").count(),
            1
        );
    }

    #[test]
    fn victory_txt_update_preserves_utf16_and_ansi_hand_added_settings_in_order() {
        let home = xiaohu_core::test_home::TestHome::new("victory-txt-utf16");
        let path = home.victory_settings();
        let initial = "# my custom switches\r\n\
            XIAOHU_RT_COUNTERS=1\r\n\
            VICTORY_HW_RT=0\r\n\
            XIAOHU_STREAM_BUDGET=2200\r\n\
            \r\n\
            VICTORY_RAM16_PROFILE=1\r\n";
        let mut utf16 = vec![0xFFu8, 0xFE];
        utf16.extend(initial.encode_utf16().flat_map(u16::to_le_bytes));
        std::fs::write(&path, &utf16).unwrap();

        victory_txt::update("VICTORY_HW_RT", "1").expect("update UTF-16 victory-settings.txt");
        let saved = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = saved.split("\r\n").collect();
        assert_eq!(lines[0], victory_txt::header());
        assert_eq!(lines[1], "# my custom switches");
        assert_eq!(lines[2], "XIAOHU_RT_COUNTERS=1");
        assert_eq!(lines[3], "VICTORY_HW_RT=1");
        assert_eq!(lines[4], "XIAOHU_STREAM_BUDGET=2200");
        assert_eq!(lines[5], "");
        assert_eq!(lines[6], "VICTORY_RAM16_PROFILE=1");
        assert_eq!(lines.len(), 8);

        // Non-UTF-8 ANSI comment byte must also preserve every hand-added line instead of wiping.
        std::fs::write(&path, b"# r\xE9glages\r\nXIAOHU_RT_COUNTERS=1\r\nXIAOHU_STREAM_BUDGET=2200\r\n").unwrap();
        victory_txt::update("XIAOHU_VSYNC", "1").expect("update ANSI-commented victory-settings.txt");
        let saved_ansi = std::fs::read_to_string(&path).unwrap();
        assert!(saved_ansi.contains("XIAOHU_RT_COUNTERS=1\r\n"), "{saved_ansi:?}");
        assert!(saved_ansi.contains("XIAOHU_STREAM_BUDGET=2200\r\n"), "{saved_ansi:?}");
        assert!(saved_ansi.contains("XIAOHU_VSYNC=1\r\n"), "{saved_ansi:?}");
    }

    #[test]
    fn victory_txt_remove_keys_keeps_hand_added_lines_and_the_file() {
        let home = xiaohu_core::test_home::TestHome::new("victory-txt-reset");
        let path = home.victory_settings();
        let initial = format!(
            "{}\r\n# keep this note\r\nXIAOHU_RT_COUNTERS=1\r\nVICTORY_HW_RT=1\r\nXIAOHU_STREAM_BUDGET=2200\r\nVICTORY_MENU_DLSS=quality\r\nVICTORY_RAM16_PROFILE=1\r\n",
            victory_txt::header()
        );
        std::fs::write(&path, &initial).unwrap();

        let kept = victory_txt::remove_keys(&["VICTORY_HW_RT", "VICTORY_MENU_DLSS"])
            .expect("remove managed keys");
        assert_eq!(kept.as_deref(), Some(path.as_path()));
        let after = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = after.split("\r\n").collect();
        assert_eq!(lines[0], victory_txt::header());
        assert_eq!(lines[1], "# keep this note");
        assert_eq!(lines[2], "XIAOHU_RT_COUNTERS=1");
        assert_eq!(lines[3], "XIAOHU_STREAM_BUDGET=2200");
        assert_eq!(lines[4], "VICTORY_RAM16_PROFILE=1");
        assert_eq!(lines.len(), 6);

        // Only managed keys and the header: the header stays, so that no older file takes this one's place.
        let managed_only = format!("{}\r\nVICTORY_HW_RT=1\r\n", victory_txt::header());
        std::fs::write(&path, &managed_only).unwrap();
        let removed = victory_txt::remove_keys(&["VICTORY_HW_RT"]).expect("remove last managed key");
        assert_eq!(removed.as_deref(), Some(path.as_path()));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), format!("{}\r\n", victory_txt::header()));
        victory_txt::remove_keys(&["VICTORY_HW_RT"]).expect("nothing left to remove");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), format!("{}\r\n", victory_txt::header()));

        // No file and no older one in use: none is made.
        std::fs::remove_file(&path).unwrap();
        assert_eq!(victory_txt::remove_keys(&["VICTORY_HW_RT"]).expect("no file"), None);
        assert!(!path.exists());
    }

    #[test]
    fn a_reset_takes_only_the_controller_and_the_pipelines_folder_over_from_an_older_file() {
        for (key, own) in [
            ("XIAOHU_PAD_BIND_A", true),
            ("victory_pad_left_deadzone", true),
            ("XIAOHU_PAD_VIBRATION", true),
            ("XIAOHU_PADDLE", false),
            ("XIAOHU_DUALSENSE", false),
            ("XIAOHU_", false),
        ] {
            assert_eq!(victory_txt::is_controller_line(key), own, "{key}");
        }
        // The folder of the saves is this start's, named by the launcher: an old line must not send the player elsewhere.
        let older = "\u{FEFF}# old\r\nVICTORY_HW_RT=1\r\nXIAOHU_PAD_BIND_A=pad:b\r\nXIAOHU_DATA_DIR=D:\\old\r\nXIAOHU_PIPELINE_CACHE_DIR=E:\\my pipelines\r\nXIAOHU_CACHE_DIR=E:\\old\r\nXIAOHU_PAD_LEFT_DEADZONE=10";
        assert_eq!(
            victory_txt::own_text(older, &["VICTORY_HW_RT"]),
            format!(
                "{}\r\nXIAOHU_PAD_BIND_A=pad:b\r\nXIAOHU_PIPELINE_CACHE_DIR=E:\\my pipelines\r\nXIAOHU_PAD_LEFT_DEADZONE=10\r\n",
                victory_txt::header()
            )
        );
        assert_eq!(victory_txt::own_text("", &[]), format!("{}\r\n", victory_txt::header()));
    }

    #[test]
    fn victory_txt_update_clears_stale_shadowing_alias_only_when_present() {
        let home = xiaohu_core::test_home::TestHome::new("victory-txt-alias");
        let path = home.victory_settings();
        let initial = "# custom note\r\nXIAOHU_HW_RT=1\r\nXIAOHU_RT_COUNTERS=1\r\n";
        std::fs::write(&path, initial).unwrap();

        victory_txt::update_many_clearing_aliases(&[("VICTORY_HW_RT", "0")], &["XIAOHU_HW_RT"])
            .expect("clear stale XIAOHU_HW_RT alias");
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("XIAOHU_HW_RT=\r\n"), "{saved:?}");
        assert!(saved.contains("VICTORY_HW_RT=0\r\n"), "{saved:?}");
        assert!(saved.contains("XIAOHU_RT_COUNTERS=1\r\n"), "{saved:?}");

        // When the alias is absent, it is not added as a stray empty line.
        std::fs::write(&path, "# fresh\r\nXIAOHU_RT_COUNTERS=1\r\n").unwrap();
        victory_txt::update_many_clearing_aliases(&[("VICTORY_HW_RT", "1")], &["XIAOHU_HW_RT"])
            .expect("update without absent alias");
        let saved2 = std::fs::read_to_string(&path).unwrap();
        assert!(saved2.contains("VICTORY_HW_RT=1\r\n"), "{saved2:?}");
        assert!(!saved2.contains("XIAOHU_HW_RT="), "{saved2:?}");
    }

    #[cfg(windows)]
    #[test]
    fn victory_txt_update_preserves_existing_file_and_cleans_temp_when_locked() {
        use std::os::windows::fs::OpenOptionsExt as _;

        let home = xiaohu_core::test_home::TestHome::new("victory-txt-locked");
        let path = home.victory_settings();
        std::fs::write(&path, "VICTORY_HW_RT=1\r\nXIAOHU_RT_COUNTERS=1\r\n").unwrap();

        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        let err = victory_txt::update("VICTORY_HW_RT", "0");
        drop(held);

        assert!(err.is_err(), "locked victory-settings.txt must fail instead of wiping");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "VICTORY_HW_RT=1\r\nXIAOHU_RT_COUNTERS=1\r\n"
        );
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".new"))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");
    }

    /// Every start reason in the settings table must map to a catalogue key
    /// that exists, and the overlay must use that translated sentence. Unlike
    /// a list of pairs, this catches a new When::Start row automatically.
    #[test]
    fn every_start_reason_in_the_table_has_a_localised_sentence() {
        let in_the_table = SETTINGS.iter().filter_map(|setting| match setting.when {
            When::Start(why) => Some(why),
            _ => None,
        });
        for why in in_the_table.chain([super::super::STREAMLINE_MAKES_FRAMES]) {
            let key = start_reason_key(why).unwrap_or_else(|| panic!("no locale key for start reason: {why}"));
            assert!(
                xiaohu_core::i18n::lookup(key).is_some(),
                "locale key {key} for start reason {why} is missing from the catalogues"
            );
            let expected = xiaohu_core::i18n::format("menu.effect.start", &[&xiaohu_core::i18n::text(key)]);
            assert_eq!(when_localized(When::Start(why)), expected, "{why}");
        }
    }

    #[test]
    fn a_plain_value_ends_at_its_first_semicolon_or_hash_as_before() {
        let file = File::parse("[picture]\na = x;note\nb = x#note\nc = x ; note\nd = ; nothing\ne = D:\\C# games\n");
        let entries: Vec<(&str, &str)> = file.entries().map(|e| (e.key, e.value)).collect();
        assert_eq!(entries, [("a", "x"), ("b", "x"), ("c", "x"), ("d", ""), ("e", "D:\\C")]);
    }

    #[test]
    fn a_quoted_value_keeps_its_semicolons_and_hashes() {
        let file = File::parse(concat!(
            "[untested]\n",
            "a = \"D:\\My #1 games\\cache\" ; mine\n",
            "b = \"E:\\a ; b\"#note\n",
            "c = \"D:\\C# games\"\n",
            "d = \" padded \"\n",
            "e = \"no end ; cut\n",
            "f = \"\"a\" b\" ; q\n",
            "g = \"a\"junk ; j\n",
            "h = a\"b\n",
            "i = \"b\" ; x\"\n",
            "j = \"b\" ; x\"y\n",
            "k = \"D:\\games\" ; \"old\"\n",
        ));
        let entries: Vec<(&str, &str)> = file.entries().map(|e| (e.key, e.value)).collect();
        assert_eq!(
            entries,
            [
                ("a", "D:\\My #1 games\\cache"),
                ("b", "E:\\a ; b"),
                ("c", "D:\\C# games"),
                ("d", " padded "),
                ("e", "\"no end"),
                ("f", "\"a\" b"),
                ("g", "\"a\"junk"),
                ("h", "a\"b"),
                ("i", "b"),
                ("j", "b"),
                ("k", "D:\\games"),
            ]
        );
        let comments: Vec<Option<&str>> = file.lines.iter().skip(1).map(|l| inline_comment(l)).collect();
        assert_eq!(
            comments,
            [
                Some("; mine"),
                Some("#note"),
                None,
                None,
                Some("; cut"),
                Some("; q"),
                Some("; j"),
                None,
                Some("; x\""),
                Some("; x\"y"),
                Some("; \"old\""),
            ]
        );
    }

    #[test]
    fn a_folder_saved_from_the_menu_reads_back_whole() {
        for folder in [
            "D:\\My #1 games\\cache",
            "D:\\My ; archive\\cache",
            "D:\\C# games",
            "E:\\a;b",
            "\"foo",
            "\"a\" b\"",
            " x\" ",
        ] {
            let mut file = File::parse("[untested]\npipeline_cache_dir = D:\\old ; moved\n");
            file.set("pipeline_cache_dir", folder, Page::Untested);
            assert_eq!(
                file.text(),
                format!("[untested]\npipeline_cache_dir = \"{folder}\" ; moved\n")
            );
            let entries: Vec<(&str, &str)> = file.entries().map(|e| (e.key, e.value)).collect();
            assert_eq!(entries, [("pipeline_cache_dir", folder)], "{folder}");
            // Saved again, the comment is still found after the quotes.
            file.set("pipeline_cache_dir", folder, Page::Untested);
            assert_eq!(
                file.text(),
                format!("[untested]\npipeline_cache_dir = \"{folder}\" ; moved\n")
            );
        }
        // A value that needs no quotes is written plain, as before.
        let mut file = File::parse("[untested]\npipeline_cache_dir = \"D:\\x #1\"\n");
        file.set("pipeline_cache_dir", "D:\\xiaohu cache", Page::Untested);
        assert_eq!(file.text(), "[untested]\npipeline_cache_dir = D:\\xiaohu cache\n");
    }
}
