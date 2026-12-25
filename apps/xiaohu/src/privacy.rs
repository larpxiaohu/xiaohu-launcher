//! What must not leave this PC in a bundle of logs (`zip-logs`): who the
//! player is. [`Mask::text`] takes out, wherever it stands in a line,
//! - everything below a user's folder, however the path is written: with a
//!   drive, `\\?\`, `\Device\...`, `/home/...`, `%USERPROFILE%`, either
//!   separator, doubled ones;
//! - the names of the user and of this PC, which Windows is asked for;
//! - other PCs on the network, e-mail addresses, hardware addresses, what
//!   tells one device from the next of its kind, names of sound devices
//!   ("Sam's AirPods") and of pads, and the values of fields such as `serial=`
//!   or `ssid=`.
//!
//! A line is masked whole, never after it was cut. Where a path has no end that
//! can be told (a name may hold spaces), rather too much goes than too little.
//! `scripts\report.ps1` has rules of its own for the same (`Protect-Text`).

use std::sync::OnceLock;

const USER: &str = "<user>";
const COMPUTER: &str = "<computer>";
const FOLDER: &str = "<user folder>";
const PATH: &str = "<path>";
const DEVICE: &str = "<device>";
const LEFT_OUT: &str = "<left out>";

/// Words our logs are full of, some of which are names too ("Max", "Mark").
/// A user or a PC called so is masked where it is written with a capital, as a
/// name is; taking every "max" out would hide nobody and spoil the file.
const LOG_WORDS: &str = " a admin administrator all alt amd an and any app are as at auto base be bill bin bit box \
    buffer build by cache call can card chance chase child cl cold compute copy cpu dan data date day debug default \
    desktop dev device dir disk display do dx end err error fast file fps frame free from game gamer gb gen gpu grant \
    guest guard hash heap home host id in info input intel is it kb key la lane laptop last lee light line list load \
    local lock log long low main make mark mask max may mb me mean media memory menu min mode ms my name new no \
    none not nvidia of off old on one or out own owner page pass pat path pc pipeline play player pool power present \
    public queue radeon ram ray read ready render rest rich rob root run save scale set shader short size slow \
    start steam step stream system table temp test texture the thread tick time title to total trace true uma unit \
    up update upload use user users value version view wait warm warn wave wide will win window windows with \
    work worker world write x xbox xiaohu victory yes ";

/// Those of [`LOG_WORDS`] people are called by. With a capital they are taken out
/// also where Windows has the name without one: the account is `max`, a line
/// says "Max".
const GIVEN_NAMES: &str = " bill bin chance chase dan grant lee mark max may pat ram ray rich rob uma will ";

/// Words in the names pads are sold under. A name of these alone says what kind
/// of pad it is and stays; any other can be the player's own ("Sam's pad").
const PAD_WORDS: &str = " 8bitdo adaptive bluetooth controller deck dualsense dualshock edge elite f310 f710 for gamepad \
    hid joystick logitech microsoft nintendo one playstation pro ps3 ps4 ps5 series sony steam switch usb virtual \
    windows wireless xbox xinput ";

/// Whether `word` is one of `words`, which are written ` like this `, in any case.
fn is_one_of(words: &str, word: &str) -> bool {
    words.split_whitespace().any(|w| w.eq_ignore_ascii_case(word))
}

/// The words of a field whose value is about the player or one device of theirs.
const PRIVATE_FIELDS: [&str; 19] = [
    "serial", "serialnumber", "serial_number", "ssid", "bssid", "gamertag", "xuid", "username", "user_name",
    "account", "account_name", "accountname", "hostname", "computername", "computer_name", "machine_name", "email",
    "e-mail", "mac_address",
];
/// The same in two words: `Serial number:`.
const PRIVATE_FIELDS_OF_TWO: [(&str, &str); 8] = [
    ("serial", "number"), ("user", "name"), ("account", "name"), ("computer", "name"), ("machine", "name"),
    ("network", "name"), ("host", "name"), ("mac", "address"),
];

/// Folders of Windows' variables that lie below a user's.
const USER_VARIABLES: [&str; 9] = [
    "userprofile", "localappdata", "appdata", "temp", "tmp", "homepath", "onedrive", "onedriveconsumer",
    "onedrivecommercial",
];

/// Our own files below a user's folder: `AppData\Local\victory\<one of these>`.
/// Their names hold no spaces, so the text after such a path can stay.
const OWN_FILES: [&str; 9] = [
    "cache", "cache-v3", "logs", "data", "nvidia-sdk", "warmed", "victory-settings.txt", "bindings.ini", "controls.txt",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Whose {
    User,
    Computer,
}

struct Name {
    text: String,
    whose: Whose,
    /// One of [`LOG_WORDS`]: only as it is written.
    as_written: bool,
}

pub(crate) struct Mask {
    /// The longest first.
    names: Vec<Name>,
    /// Users' folders that need not lie below `Users`, by their components.
    folders: Vec<Vec<String>>,
}

/// A private folder in a line: `line[..cut]` stays, `shown` stands for what is
/// between `cut` and `rest`, and the private path goes on at `rest`.
struct Found {
    cut: usize,
    rest: usize,
    shown: &'static str,
    /// The next component is the user's name.
    named: bool,
}

fn is_sep(c: char) -> bool {
    c == '/' || c == '\\'
}

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn same_letter(a: char, b: char) -> bool {
    a == b || a.to_lowercase().eq(b.to_lowercase())
}

/// Whether two characters beside each other are of one word. Chinese, Japanese
/// and Korean are written without spaces: there a name can stand in the middle.
fn one_word(a: Option<char>, b: Option<char>) -> bool {
    let of_word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() && c < '\u{2E80}');
    of_word(a) && of_word(b)
}

/// Whether a path can begin after `before`.
fn path_may_begin(before: Option<char>) -> bool {
    before.is_none_or(|c| c.is_whitespace() || matches!(c, '=' | '(' | '[' | '"' | '\'' | '`' | ',' | ';' | '>'))
}

fn begins_with_drive(text: &str) -> bool {
    let mut chars = text.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic()) && chars.next() == Some(':') && chars.next().is_some_and(is_sep)
}

/// The length of the separators `text` begins with.
fn seps(text: &str) -> usize {
    text.len() - text.trim_start_matches(is_sep).len()
}

/// The length of a field's name with its `=` at the start of `text`, 3 letters
/// at least: `entries=`.
fn field(text: &str) -> Option<usize> {
    let n = text.len() - text.trim_start_matches(is_ident).len();
    (n >= 3 && text.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && text[n..].starts_with('='))
        .then_some(n + 1)
}

/// Where in `text` the next ` field=` begins (at its space).
fn next_field(text: &str) -> Option<usize> {
    text.char_indices()
        .filter(|(_, c)| c.is_whitespace())
        .find(|&(i, c)| field(&text[i + c.len_utf8()..]).is_some())
        .map(|(i, _)| i)
}

/// Where the value ends that begins at `at`: at the next field, or with the
/// line. Text in quotes (`"Sam's \"x\" abc=1"`) is of the value to its closing one.
fn value_end(line: &str, at: usize) -> usize {
    let mut from = at;
    if line[at..].starts_with('"') {
        let mut escaped = false;
        let closing = line[at + 1..].char_indices().find(|&(_, c)| {
            let closes = c == '"' && !escaped;
            escaped = c == '\\' && !escaped;
            closes
        });
        let Some((i, _)) = closing else { return line.len() };
        from = at + 1 + i + 1;
    }
    next_field(&line[from..]).map_or(line.len(), |n| from + n)
}

/// The quote a path that ends `before` stands in, if any.
fn open_quote(before: &str) -> Option<char> {
    for (i, q) in before.char_indices().rev().filter(|(_, c)| matches!(c, '"' | '\'' | '`')) {
        let inside = &before[i + 1..];
        if inside.contains(q) {
            return None;
        }
        if begins_with_drive(inside) || inside.starts_with(|c: char| is_sep(c) || c == '%' || c == '~') || inside.starts_with("file:") {
            return Some(q);
        }
    }
    None
}

/// Where the quote `q` closes in `text`. An apostrophe inside a name
/// (`Sam's Saves`, `the Sams' Saves\x`) does not close, nor does one written
/// twice, as the launcher's lines have it (`'C:\Users\Sam''s\x'`).
fn closing(text: &str, q: char) -> Option<usize> {
    let at: Vec<usize> = text.match_indices(q).map(|(i, _)| i).collect();
    let mut second_of_two = false;
    at.iter().enumerate().find_map(|(n, &i)| {
        if std::mem::take(&mut second_of_two) {
            return None;
        }
        if at.get(n + 1) == Some(&(i + 1)) {
            second_of_two = true;
            return None;
        }
        let after = &text[i + 1..];
        let inside_a_word = after.starts_with(char::is_alphanumeric);
        let goes_on = at.get(n + 1).is_some_and(|&next| {
            let between = &text[i + 1..next];
            between.contains(is_sep) && path_begins(between).is_none()
        });
        (!inside_a_word && !goes_on).then_some(i)
    })
}

/// Where in `text` another whole path begins, not at its start.
fn path_begins(text: &str) -> Option<usize> {
    let mut before = None;
    for (i, c) in text.char_indices() {
        let here = &text[i..];
        if i > 0 {
            let of_word = before.is_some_and(char::is_alphanumeric);
            if (!of_word && begins_with_drive(here))
                || (is_sep(c) && path_may_begin(before) && here[seps(here)..].starts_with(char::is_alphanumeric))
            {
                return Some(i);
            }
        }
        before = Some(c);
    }
    None
}

/// Where the private path ends that goes on with `text`, unquoted.
fn path_end(text: &str) -> usize {
    let other = path_begins(text).unwrap_or(text.len());
    let end = text[..other].find(['"', '<', '>', '|']).unwrap_or(other);
    let text_here = &text[..end];
    if let Some(n) = own_file(text_here) {
        return n;
    }
    let leaf = text_here.rfind(is_sep).map_or(0, |i| i + 1);
    let last = &text_here[leaf..];
    // A name holds no colon.
    let colon = last.char_indices().find(|&(i, c)| {
        c == ':' && last[i + 1..].chars().next().is_none_or(|n| n.is_whitespace() || n.is_ascii_digit())
    });
    let stop = [colon.map(|(i, _)| i), next_field(last)].into_iter().flatten().min();
    if let Some(n) = stop {
        return leaf + n;
    }
    if end == text.len() {
        return end;
    }
    // Up to what stands before the other path: ` mix=C:\...`, `, D:\...`.
    let between = [' ', ',', ';', '(', '[', '\'', '`'];
    let kept = text_here.trim_end_matches(between);
    if let Some(name) = kept.strip_suffix('=') {
        let without = name.trim_end_matches(is_ident);
        if without.ends_with(char::is_whitespace) {
            return without.trim_end_matches(between).len();
        }
    }
    kept.len()
}

/// The length of a path of ours below a user's folder ([`OWN_FILES`]).
fn own_file(text: &str) -> Option<usize> {
    let mut parts = text.split(is_sep).filter(|p| !p.is_empty());
    let is = |part: Option<&str>, wanted: &[&str]| part.is_some_and(|p| wanted.iter().any(|w| p.eq_ignore_ascii_case(w)));
    let first = parts.next();
    // (The user's name may stand first.)
    if !is(first, &["AppData"]) && !is(parts.next(), &["AppData"]) {
        return None;
    }
    if !is(parts.next(), &["Local"]) || !is(parts.next(), &["victory", "xiaohu"]) {
        return None;
    }
    let file = parts.next()?;
    let at = file.as_ptr() as usize - text.as_ptr() as usize;
    let simple = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') || is_sep(c);
    let n = text[at..].len() - text[at..].trim_start_matches(simple).len();
    let own = &text[at..at + n];
    let name = own.split(is_sep).next().unwrap_or_default();
    // Not the saves: whose name one has is the game's or the player's affair.
    (OWN_FILES.iter().any(|w| name.eq_ignore_ascii_case(w)) && !own.to_ascii_lowercase().contains("save")).then_some(at + n)
}

/// Where `part` ends in `text` if `text` starts with it, in any case.
fn component_end(text: &str, part: &str) -> Option<usize> {
    let mut rest = text;
    for wanted in part.chars() {
        let found = rest.chars().next().filter(|&c| same_letter(c, wanted))?;
        rest = &rest[found.len_utf8()..];
    }
    Some(text.len() - rest.len())
}

/// The length of the folder `parts` at the start of `text`, with either
/// separator, doubled or not.
fn folder_at(text: &str, parts: &[String]) -> Option<usize> {
    let mut at = 0;
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            let n = seps(&text[at..]);
            if n == 0 {
                return None;
            }
            at += n;
        }
        at += component_end(&text[at..], part)?;
    }
    // `Alice2` and `Alice.bak` are other folders.
    let next = text[at..].chars().next();
    next.is_none_or(|c| !c.is_alphanumeric() && !matches!(c, '.' | '_' | '-')).then_some(at)
}

/// The length of what stands before a PC's name in the long forms of a network
/// path, behind its first separators: `?\UNC\` of `\\?\UNC\PC\share`.
fn network_root(text: &str) -> Option<usize> {
    const ROOTS: [[&str; 2]; 5] =
        [["?", "UNC"], [".", "UNC"], ["??", "UNC"], ["Device", "Mup"], ["Device", "LanmanRedirector"]];
    ROOTS.iter().find_map(|root| {
        let mut at = 0;
        for part in root {
            at += component_end(&text[at..], part)?;
            let n = seps(&text[at..]);
            if n == 0 {
                return None;
            }
            at += n;
        }
        Some(at)
    })
}

/// The length of `name` at the start of `text`, in any case. Where the text was
/// written or read with a wrong code page, letters beyond ASCII stand there as
/// others or as question marks (`M??ria`).
fn name_at(text: &str, name: &str) -> Option<usize> {
    if let Some(n) = component_end(text, name) {
        return Some(n);
    }
    if name.is_ascii() || name.chars().filter(char::is_ascii_alphanumeric).count() < 3 {
        return None;
    }
    let mut rest = text;
    let mut letters = name.chars().peekable();
    while let Some(c) = letters.next() {
        if c.is_ascii() {
            rest = &rest[component_end(rest, c.encode_utf8(&mut [0; 4]))?..];
            continue;
        }
        let mut most = 4;
        while letters.next_if(|c| !c.is_ascii()).is_some() {
            most += 4;
        }
        let garbled: usize =
            rest.chars().take(most).take_while(|c| !c.is_ascii() || *c == '?').map(char::len_utf8).sum();
        if garbled == 0 {
            return None;
        }
        rest = &rest[garbled..];
    }
    Some(text.len() - rest.len())
}

/// `line` without the colour codes a console log holds. (The letter that ends
/// one would stand before a name as if it were of the same word.)
fn without_colours(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(at) = rest.find("\u{1b}[") {
        out.push_str(&rest[..at]);
        let code = &rest[at + 2..];
        rest = match code.find(|c: char| !c.is_ascii_digit() && c != ';') {
            Some(end) => &code[end + code[end..].chars().next().map_or(0, char::len_utf8)..],
            None => "",
        };
    }
    out.push_str(rest);
    out
}

/// `line` with every part `find` gives, looking from a place on, replaced.
fn replace_each(line: &str, mut find: impl FnMut(&str, usize) -> Option<(usize, usize, &'static str)>) -> String {
    let mut out = String::with_capacity(line.len());
    let mut copied = 0;
    while let Some((from, to, shown)) = find(line, copied) {
        out.push_str(&line[copied..from]);
        out.push_str(shown);
        copied = to;
        if from == to {
            // Nothing taken out: go on behind it.
            let Some(c) = line[to..].chars().next() else { break };
            out.push(c);
            copied += c.len_utf8();
        }
    }
    out.push_str(&line[copied..]);
    out
}

/// What tells one device from another of its kind: the part behind
/// `VID_054C&PID_0CE6` in its path, a sound device's name and its number, a
/// pad's name.
fn devices(line: &str) -> String {
    let small = line.to_ascii_lowercase();
    let end_of_word = |from: usize| {
        line[from..].find(|c: char| c.is_whitespace() || is_sep(c) || matches!(c, '#' | '"' | '\'' | ',')).map_or(line.len(), |n| from + n)
    };
    // The fields our sound code tells a device's name under (wasapi.rs, spatial_fallback.rs).
    let sound: &[&str] =
        if ["endpoint", "wasapi", "audio: "].iter().any(|w| small.contains(*w)) { &[" name=", " endpoint="] } else { &[] };
    replace_each(line, |line, from| {
        let mut hits = Vec::new();
        for kind in ["pid_", "pid&", "subsys_"] {
            for (i, _) in small[from..].match_indices(kind) {
                let end = end_of_word(from + i);
                if !line[end..].starts_with(|c: char| is_sep(c) || c == '#') {
                    continue;
                }
                let own = end + seps(&line[end..]).max(1);
                let own_end = end_of_word(own);
                if own_end > own && !line[own..].starts_with(['<', '{']) {
                    hits.push((own, own_end, DEVICE));
                    break;
                }
            }
        }
        // Bluetooth's: `DEV_A1B2C3D4E5F6`.
        for (i, _) in small[from..].match_indices("dev_") {
            let at = from + i + 4;
            let n = small[at..].bytes().take_while(u8::is_ascii_hexdigit).count();
            if n == 12 {
                hits.push((at, at + n, DEVICE));
                break;
            }
        }
        if let Some(i) = small[from..].find("{0.0.")
            && let Some(guid) = line[from + i..].find("}.{")
            && let Some(end) = line[from + i + guid + 3..].find('}')
        {
            hits.push((from + i, from + i + guid + 3 + end + 1, DEVICE));
        }
        for field in sound {
            for (i, _) in small[from..].match_indices(*field) {
                let at = from + i + field.len();
                let end = value_end(line, at);
                if end > at && !line[at..].starts_with('<') && !line[at..].starts_with("\"<unknown>\"") {
                    hits.push((at, end, "<sound device>"));
                    break;
                }
            }
        }
        for said in ["host pads: connected: ", "host pads: disconnected: "] {
            let Some(at) = small[from..].find(said).map(|i| from + i + said.len()) else { continue };
            let end = value_end(line, at);
            let of_its_kind = line[at..end]
                .split(|c: char| !c.is_alphanumeric())
                .all(|w| w.len() < 2 || w.bytes().all(|b| b.is_ascii_digit()) || is_one_of(PAD_WORDS, w));
            if !of_its_kind && !line[at..].starts_with('<') {
                hits.push((at, end, "<pad>"));
            }
        }
        hits.into_iter().min()
    })
}

/// The values of [`PRIVATE_FIELDS`], after `=` or `:`.
fn fields(line: &str) -> String {
    let small = line.to_ascii_lowercase();
    let of_key = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    let bytes = small.as_bytes();
    let find = |line: &str, from: usize| {
        let mut at = from;
        while at < bytes.len() {
            if !of_key(bytes[at]) || (at > 0 && of_key(bytes[at - 1])) {
                at += 1;
                continue;
            }
            let end = at + bytes[at..].iter().take_while(|&&b| of_key(b)).count();
            let key = &small[at..end];
            let before = small[..at].trim_end();
            let private = PRIVATE_FIELDS.iter().any(|f| key == *f || key.strip_suffix(*f).is_some_and(|k| k.ends_with('_')))
                || PRIVATE_FIELDS_OF_TWO.iter().any(|(first, second)| key == *second && at > before.len() && before.ends_with(*first));
            // `"serial": "x"`, `serial = x`
            let after = small[end..].trim_start_matches(['"', '\'']).trim_start_matches(' ');
            if private && after.starts_with(['=', ':']) {
                let value = after[1..].trim_start_matches(' ');
                let start = line.len() - value.len();
                let (start, stop) = match value.chars().next() {
                    Some(q @ ('"' | '\'')) => (start + 1, value[1..].find(q).map_or(line.len(), |n| start + 1 + n)),
                    _ => {
                        let n = value.find([',', ';', '"']).unwrap_or(value.len());
                        (start, start + next_field(&value[..n]).unwrap_or(n))
                    }
                };
                let said = small[start..stop].trim();
                let a_number = said.len() < 6 && said.bytes().all(|b| b.is_ascii_digit());
                let a_word = ["true", "false", "none", "yes", "no", "on", "off", "unknown"].contains(&said);
                if !a_number && !a_word && !said.starts_with('<') {
                    return Some((start, stop, LEFT_OUT));
                }
            }
            at = end;
        }
        None
    };
    replace_each(line, find)
}

/// `a.b+c@example.org`, `A1:B2:C3:D4:E5:F6`, and PCs with the names Windows
/// makes up (`DESKTOP-1A2B3C4`), this one or another.
fn addresses(line: &str) -> String {
    let of_mail = |c: char| c.is_alphanumeric() || matches!(c, '.' | '_' | '+' | '-' | '%');
    let mails = replace_each(line, |line, from| {
        line[from..].match_indices('@').find_map(|(i, _)| {
            let at = from + i;
            let start = from + line[from..at].trim_end_matches(of_mail).len();
            let host = &line[at + 1..];
            let host = &host[..host.len() - host.trim_start_matches(of_mail).len()];
            let host = host.trim_end_matches(['.', '-']);
            (start < at && host.contains('.') && !host.starts_with('.')).then_some((start, at + 1 + host.len(), "<e-mail>"))
        })
    });
    replace_each(&mails, |line, from| {
        let mut before = line[..from].chars().next_back();
        for (i, c) in line[from..].char_indices() {
            let at = from + i;
            let starts = !one_word(before, Some(c));
            before = Some(c);
            if !starts || !c.is_ascii_alphanumeric() {
                continue;
            }
            let bytes = &line.as_bytes()[at..];
            if bytes.len() >= 17
                && matches!(bytes[2], b':' | b'-')
                && bytes[..17].iter().enumerate().all(|(n, b)| if n % 3 == 2 { *b == bytes[2] } else { b.is_ascii_hexdigit() })
                && !bytes.get(17).is_some_and(|b| b.is_ascii_alphanumeric() || *b == bytes[2])
            {
                return Some((at, at + 17, "<address>"));
            }
            for kind in ["DESKTOP-", "LAPTOP-", "WIN-"] {
                if let Some(n) = component_end(&line[at..], kind) {
                    let made_up = bytes[n..].iter().take_while(|b| b.is_ascii_alphanumeric()).count();
                    if (7..=11).contains(&made_up) {
                        return Some((at, at + n + made_up, COMPUTER));
                    }
                }
            }
        }
        None
    })
}

impl Mask {
    /// `names` as Windows gives them; `folders`: users' folders, wherever they are.
    pub(crate) fn new(names: &[(String, Whose)], folders: &[String]) -> Self {
        let mut all: Vec<Name> = Vec::new();
        let mut add = |text: &str, whose: Whose| {
            let text = text.trim();
            let as_written = is_one_of(LOG_WORDS, text);
            // (`max` and `Max` are two where only the one as written is looked for.)
            let there = |n: &Name| if as_written { n.text == text } else { n.text.eq_ignore_ascii_case(text) };
            if text.chars().count() < 2 || all.iter().any(there) {
                return;
            }
            all.push(Name { text: text.to_owned(), whose, as_written });
            if is_one_of(GIVEN_NAMES, text) {
                let capital = text[..1].to_ascii_uppercase() + &text[1..].to_ascii_lowercase();
                if capital != text {
                    all.push(Name { text: capital, whose, as_written });
                }
            }
        };
        for (name, whose) in names {
            add(name, *whose);
            if *whose == Whose::Computer {
                continue;
            }
            // `Jane Doe`, `Jane%20Doe`, `JANEDO~1` (Windows' short form), and each word of it.
            add(&name.replace(' ', "%20"), *whose);
            let short: String = name.chars().filter(|c| c.is_ascii_alphanumeric()).take(6).collect();
            // (Of a name in other letters nothing is left: `~1` alone is no name.)
            if short.len() >= 3 && (name.chars().count() > 8 || name.contains(' ')) {
                for n in 1..=4 {
                    add(&format!("{short}~{n}"), *whose);
                }
            }
            for word in name.split_whitespace().filter(|w| w.chars().count() >= 3) {
                add(word, *whose);
            }
        }
        all.sort_by_key(|n| std::cmp::Reverse(n.text.len()));
        let mut folders: Vec<Vec<String>> = folders
            .iter()
            .map(|f| f.split(is_sep).filter(|p| !p.is_empty()).map(str::to_owned).collect())
            // (Nothing below a drive alone is a user's.)
            .filter(|parts: &Vec<String>| parts.len() >= 2)
            // (One below `Users` is found by that.)
            .filter(|parts: &Vec<String>| !parts[1].eq_ignore_ascii_case("Users"))
            .collect();
        // The outermost alone: `AppData` is below the user's own.
        folders.sort_by_key(Vec::len);
        let mut outer: Vec<Vec<String>> = Vec::new();
        for folder in folders {
            let below = |o: &Vec<String>| o.len() <= folder.len() && o.iter().zip(&folder).all(|(a, b)| component_end(b, a) == Some(b.len()));
            if !outer.iter().any(below) {
                outer.push(folder);
            }
        }
        Mask { names: all, folders: outer }
    }

    /// With what Windows says of this PC and its user, asked once.
    pub(crate) fn of_this_pc() -> &'static Mask {
        static MASK: OnceLock<Mask> = OnceLock::new();
        MASK.get_or_init(|| Mask::new(&own_names(), &own_folders()))
    }

    /// `input` with every line masked.
    pub(crate) fn text(&self, input: &str) -> String {
        let mut out = String::with_capacity(input.len());
        for line in input.split_inclusive('\n') {
            let body = line.trim_end_matches(['\r', '\n']);
            out.push_str(&self.line(body));
            out.push_str(&line[body.len()..]);
        }
        out
    }

    fn line(&self, line: &str) -> String {
        let line = fields(&devices(&without_colours(line)));
        self.names(&addresses(&self.paths(&line)))
    }

    /// The next private folder in `line`, from `from` on.
    fn folder(&self, line: &str, from: usize) -> Option<Found> {
        let mut before = line[..from].chars().next_back();
        for (i, c) in line[from..].char_indices() {
            let at = from + i;
            let here = &line[at..];
            let of_word = before.is_some_and(char::is_alphanumeric);
            if !of_word && let Some(n) = self.folders.iter().find_map(|f| folder_at(here, f)) {
                return Some(Found { cut: at, rest: at + n, shown: FOLDER, named: false });
            }
            if c == '%'
                && let Some(n) = here[1..].find('%')
                && here[n + 2..].starts_with(is_sep)
                && USER_VARIABLES.iter().any(|v| here[1..=n].eq_ignore_ascii_case(v))
            {
                return Some(Found { cut: at + n + 2, rest: at + n + 2, shown: "", named: false });
            }
            if c == '~' && !of_word && here[1..].starts_with(is_sep) {
                return Some(Found { cut: at + 1, rest: at + 1, shown: "", named: false });
            }
            if is_sep(c) && !before.is_some_and(is_sep) {
                let run = seps(here);
                let name = &here[run..];
                // `\\PC\share`, `//PC/share`: a PC on the network, or a path that names a device.
                let host = name.len() - name.trim_start_matches(|c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '$')).len();
                let alone = here.starts_with('\\') && name[host..].chars().next().is_none_or(|c| path_may_begin(Some(c)));
                let a_host = name.starts_with(char::is_alphanumeric) && (name[host..].starts_with(is_sep) || alone);
                // (`file:///C:/x` has no PC in it.)
                let of_address = run != 3 && (line[..at].ends_with("file:") || line[..at].ends_with("smb:"));
                if run >= 2 && (path_may_begin(before) || of_address) && a_host {
                    return Some(Found { cut: at + run, rest: at + run, shown: "", named: false });
                }
                if let Some(n) = network_root(name) {
                    return Some(Found { cut: at + run + n, rest: at + run + n, shown: "", named: false });
                }
                for users in ["Users", "home", "Documents and Settings"] {
                    let Some(n) = component_end(name, users).filter(|&n| name[n..].starts_with(is_sep)) else { continue };
                    // A folder of the game's own files, and the host of an address.
                    let head = &line[..at];
                    let game = here.starts_with('/')
                        && head.strip_suffix("data").is_some_and(|h| path_may_begin(h.chars().next_back()));
                    if !game && !head.ends_with("http:") && !head.ends_with("https:") {
                        let rest = at + run + n + seps(&name[n..]);
                        return Some(Found { cut: rest, rest, shown: "", named: true });
                    }
                }
            }
            before = Some(c);
        }
        None
    }

    fn paths(&self, line: &str) -> String {
        let mut out = String::with_capacity(line.len());
        let (mut copied, mut from) = (0, 0);
        while let Some(found) = self.folder(line, from) {
            let text = &line[found.rest..];
            let quote = open_quote(&line[..found.rest]).and_then(|q| closing(text, q));
            let private = &text[..quote.unwrap_or_else(|| path_end(text))];
            let first = private.split(is_sep).next().unwrap_or_default().trim();
            if found.named && matches!(first, "" | "." | "..") {
                // Nobody's name: masked already, or a way up.
                from = found.rest;
                if from >= line.len() {
                    break;
                }
                continue;
            }
            out.push_str(&line[copied..found.cut]);
            out.push_str(found.shown);
            let below = if found.named { &private[private.find(is_sep).unwrap_or(private.len())..] } else { private };
            let n = seps(below);
            if found.named {
                out.push_str(USER);
            }
            if !found.named && n == 0 && !found.shown.is_empty() {
                // The user's folder itself, and more text after it.
                copied = found.rest;
            } else {
                out.push_str(&below[..n]);
                if below.len() > n {
                    out.push_str(PATH);
                }
                copied = found.rest + private.len();
            }
            // (Never the same place again.)
            from = copied.max(found.rest);
            if from == found.cut {
                let Some(c) = line[from..].chars().next() else { break };
                from += c.len_utf8();
            }
        }
        out.push_str(&line[copied..]);
        out
    }

    fn names(&self, line: &str) -> String {
        if self.names.is_empty() {
            return line.to_owned();
        }
        replace_each(line, |line, from| {
            let mut before = line[..from].chars().next_back();
            for (i, c) in line[from..].char_indices() {
                let at = from + i;
                if !one_word(before, Some(c)) && !c.is_whitespace() {
                    for name in &self.names {
                        let Some(n) = name_at(&line[at..], &name.text) else { continue };
                        let last = line[at..at + n].chars().next_back();
                        if one_word(last, line[at + n..].chars().next()) {
                            continue;
                        }
                        let found = &line[at..at + n];
                        let a_name = found == name.text
                            && found.chars().any(char::is_uppercase)
                            && found.chars().any(char::is_lowercase);
                        if name.as_written && !a_name {
                            continue;
                        }
                        let shown = if name.whose == Whose::Computer { COMPUTER } else { USER };
                        return Some((at, at + n, shown));
                    }
                }
                before = Some(c);
            }
            None
        })
    }
}

/// The folders of this user, each as Windows names it.
fn own_folders() -> Vec<String> {
    ["USERPROFILE", "LOCALAPPDATA", "APPDATA", "OneDrive", "OneDriveConsumer", "OneDriveCommercial"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .filter(|v| !v.trim().is_empty())
        .collect()
}

/// The names of this user and this PC: of the account, of its folder, the one
/// it is shown with, and the PC's on the network.
fn own_names() -> Vec<(String, Whose)> {
    let mut names: Vec<(String, Whose)> = Vec::new();
    let mut add = |name: Option<String>, whose: Whose| {
        let name = name.unwrap_or_default().trim().to_owned();
        let of_windows = ["WORKGROUP", "MicrosoftAccount", "AzureAD", "Windows User", "SYSTEM"];
        if !name.is_empty() && !of_windows.iter().any(|w| name.eq_ignore_ascii_case(w)) {
            names.push((name, whose));
        }
    };
    let var = |k: &str| std::env::var(k).ok();
    for k in ["COMPUTERNAME", "USERDOMAIN"] {
        add(var(k), Whose::Computer);
    }
    add(var("LOGONSERVER").map(|s| s.trim_start_matches('\\').to_owned()), Whose::Computer);
    #[cfg(windows)]
    for name in asked::computer_names() {
        add(Some(name), Whose::Computer);
    }
    add(var("USERNAME"), Whose::User);
    add(var("USERPROFILE").and_then(|p| p.trim_end_matches(is_sep).rsplit(is_sep).next().map(str::to_owned)), Whose::User);
    #[cfg(windows)]
    {
        add(asked::user_name(), Whose::User);
        const NT: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
        const LOGON: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Authentication\LogonUI";
        // (What Windows writes there itself is nobody's name.)
        let owner = asked::setting(NT, "RegisteredOwner");
        add(owner.filter(|o| !["user", "owner", "microsoft"].iter().any(|w| o.trim().eq_ignore_ascii_case(w))), Whose::User);
        add(asked::setting(LOGON, "LastLoggedOnDisplayName"), Whose::User);
        // `MicrosoftAccount\jane.doe@example.org`: the part before the @.
        let account = asked::setting(LOGON, "LastLoggedOnUser");
        add(account.and_then(|a| a.rsplit('\\').next().and_then(|a| a.split('@').next()).map(str::to_owned)), Whose::User);
    }
    names
}

/// What the environment does not say, or a changed one says wrong.
#[cfg(windows)]
mod asked {
    use std::ffi::c_void;

    #[link(name = "kernel32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn GetComputerNameExW(kind: i32, name: *mut u16, len: *mut u32) -> i32;
    }

    #[link(name = "advapi32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn GetUserNameW(name: *mut u16, len: *mut u32) -> i32;
        fn RegGetValueW(
            key: *mut c_void,
            path: *const u16,
            value: *const u16,
            flags: u32,
            kind: *mut u32,
            data: *mut c_void,
            len: *mut u32,
        ) -> i32;
    }

    fn text(chars: &[u16]) -> Option<String> {
        let end = chars.iter().position(|&c| c == 0).unwrap_or(chars.len());
        (end > 0).then(|| String::from_utf16_lossy(&chars[..end]))
    }

    /// The short name (`ComputerNameNetBIOS`) and the whole one (`ComputerNameDnsHostname`).
    pub(super) fn computer_names() -> Vec<String> {
        [0, 1]
            .into_iter()
            .filter_map(|kind| {
                let mut name = [0u16; 256];
                let mut len = name.len() as u32;
                // SAFETY: the buffer is as long as said.
                let ok = unsafe { GetComputerNameExW(kind, name.as_mut_ptr(), &mut len) };
                (ok != 0).then(|| text(&name)).flatten()
            })
            .collect()
    }

    pub(super) fn user_name() -> Option<String> {
        let mut name = [0u16; 257];
        let mut len = name.len() as u32;
        // SAFETY: the buffer is as long as said.
        let ok = unsafe { GetUserNameW(name.as_mut_ptr(), &mut len) };
        (ok != 0).then(|| text(&name)).flatten()
    }

    /// A text below `HKEY_LOCAL_MACHINE`.
    pub(super) fn setting(path: &str, value: &str) -> Option<String> {
        const LOCAL_MACHINE: *mut c_void = 0x8000_0002_u32 as i32 as isize as *mut c_void;
        const TEXT: u32 = 0x2;
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let (path, value) = (wide(path), wide(value));
        let mut data = [0u16; 512];
        let mut len = std::mem::size_of_val(&data) as u32;
        // SAFETY: both names end with a zero, and the buffer is as long as said.
        let failed = unsafe {
            RegGetValueW(LOCAL_MACHINE, path.as_ptr(), value.as_ptr(), TEXT, std::ptr::null_mut(), data.as_mut_ptr().cast(), &mut len)
        };
        (failed == 0).then(|| text(&data)).flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mask(user: &str, computer: &str, folders: &[&str]) -> Mask {
        let folders: Vec<String> = folders.iter().map(|f| (*f).to_owned()).collect();
        Mask::new(&[(computer.to_owned(), Whose::Computer), (user.to_owned(), Whose::User)], &folders)
    }

    fn jane() -> Mask {
        mask("Jane Doe", "ROSEBUD", &[r"D:\Profiles\Jane Doe", r"E:\OneDrive - Contoso"])
    }

    /// Lines made up to get past the mask: none of these words may come out.
    #[test]
    fn nothing_of_the_player_comes_through() {
        let private = [
            "jane", "doe", "rosebud", "secret", "contoso", "sam", "placeholder", "bob", "airpods", "30242f7f", "a1b2c3",
            "home net", "4f2a", "nas", "buds", "backups",
        ];
        for line in [
            // Below a user's folder, with every kind of beginning.
            r"dir=C:\Users\Bob\Desktop\secret plans\x.txt entries=42",
            r#"open path="C:\Users\Bob\my secret\a b.txt" failed"#,
            r"'C:\Users\Bob\Sam's secret\slot one.dat' refused",
            r"'C:\Users\Bob\the Sams' secret\slot one.dat' refused",
            r"\\?\C:\Users\Bob\secret.bin",
            r"path=\Device\HarddiskVolume3\Users\Bob\Documents\secret.dat",
            r"\??\C:\Users\Bob\secret.bin and \\.\C:\Users\Bob\secret",
            r"C:\My Games\Users\Bob\secret",
            r#"{"path":"C:\\Users\\Bob\\secret\\file"}"#,
            "/home/bob/secret/a.txt: No such file",
            r"Z:\home\bob\secret\a b c",
            "file:///C:/Users/Sam Placeholder/secret/x",
            r"c:/users/BOB\secret mix=C:/Users/Bob/secret",
            r"read C:\Users\Bob\secret, D:\Profiles\jane doe\secret; E:\OneDrive - Contoso\secret",
            r"d:/profiles/JANE DOE/secret.txt",
            r"D:\\Profiles\\Jane Doe\\secret: gone",
            r"%USERPROFILE%\secret and %LocalAppData%\secret, ~/secret/x",
            r"C:\Documents and Settings\Bob\secret.txt",
            r"C:\Users\Bob",
            r"C:\Users\Sam Placeholder: access denied",
            r"C:\Users\BOBSEC~1\AppData\secret.tmp",
            r"from C:\Users\Bob\AppData\Local\victory\data\7952987A\saves\Sam 1\x to C:\Users\Bob\AppData\Local\victory\mods\Sam's secret.dll",
            // The PC and others on the network.
            r"\\NAS\share\secret file",
            r"open \\rosebud\C$\Users\Bob\x",
            "//nas/share/secret",
            "device lost on Rosebud.",
            "host rosebud.local:80",
            // The name alone, as it is written elsewhere.
            "account Jane Doe, JANE DOE; jane_save.dat Doe's (Jane)",
            "D:/JANEDO~1/x Jane%20Doe",
            "\u{1b}[3mJane\u{1b}[0m=\u{1b}[2mROSEBUD\u{1b}[0m",
            "  title said: Welcome back, Jane!",
            // Addresses, fields and devices.
            "mail jane.doe+x@mail.example.org, or <sam@example.com>",
            "serial=30242f7f0a1b size=3",
            r#"{"Serial Number": "30242F7F", "ssid" : "Home Net 5G"}"#,
            "pad_serial=30242f7f",
            "SSID: Home Net",
            "adapter A1:B2:C3:D4:E5:F6 up, a1-b2-c3-d4-e5-f6 down",
            r"pad path=\\?\hid#vid_054c&pid_0ce6&mi_03#a&30242f7f&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030} on",
            r"USB\VID_054C&PID_0CE6\30242F7F",
            r"BTHENUM\Dev_A1B2C3D4E5F6\8&1",
            "audio: WASAPI endpoint opened name=Headphones (Sam's AirPods Pro) flow=0 role=0",
            r#"audio: WASAPI endpoint stalled name="Sam's AirPods""#,
            // The lines of spatial_fallback.rs and wasapi.rs.
            r#" INFO xiaohu_hle::spatial_fallback::host: audio: the default playback device is ready again; the title is asked to go back to it (XIAOHU_AUDIO_RETRY) endpoint="Headphones (Sam's AirPods Pro)" after_s=2"#,
            r#" WARN xiaohu_hle::spatial_fallback::host: audio: spatial init failed on default endpoint endpoint="Sam's \"best\" buds abc=1 (Bob)" endpoint_id="{0.0.0.00000000}.{4f2a0000-1111-2222-3333-444455556666}" form_factor=Some(3)"#,
            r#" WARN xiaohu_hle::spatial_fallback::host: audio: another program holds the default playback device for itself alone (exclusive mode) endpoint="Sam's AirPods""#,
            " INFO xiaohu_hle::modules::wasapi: audio: IMMDevice::Activate unwrapped interface name=Sam's AirPods iid=[1, 2]",
            "audio: the device ran dry (heard as crackle or a dropout) name=Sam's AirPods holes=2",
            "host pads: connected: Sam's Xbox Controller slot=0",
            "host pads: disconnected: Bob slot=1",
            // An apostrophe as the launcher writes it, twice.
            r"# switches: VICTORY_MENU_ARGS=-Exe 'C:\Users\Sam''Bob\secret\game.exe' -Build release",
            r"VICTORY_MENU_ARGS=-Exe 'C:\Users\Bob\Sam''s secret\game.exe' VICTORY_DLSS=1",
            // The long forms of a path on the network.
            r"\\?\UNC\NAS\Backups\secret\file",
            r"copy '\\?\UNC\NAS\Sam''s Backups\x' refused",
            r"\\.\UNC\NAS\Backups and \??\UNC\NAS\Backups",
            r#"{"path":"\\\\?\\UNC\\NAS\\Backups\\x"}"#,
            "//?/unc/nas/backups/x",
            r"\Device\Mup\NAS\Backups\x and \Device\LanmanRedirector\;Z:0001\NAS\Backups",
            r"no answer from \\NAS",
            "file://nas/backups/x",
            "endpoint {0.0.0.00000000}.{4f2a0000-1111-2222-3333-444455556666} gone",
        ] {
            let clean = jane().text(line);
            let small = clean.to_lowercase();
            let through: Vec<&&str> = private.iter().filter(|w| small.contains(**w)).collect();
            assert!(through.is_empty(), "{through:?} came through: {line} -> {clean}");
            assert_eq!(jane().text(&clean), clean, "a second time changes nothing");
        }
    }

    #[test]
    fn what_a_reader_needs_stays() {
        let m = jane();
        for (line, clean) in [
            // Our own files' paths end where they end, and other fields stay.
            (
                r"2026-12-07T21:21:47Z  INFO dstorage store: read dir=C:\Users\Bob\AppData\Local\victory\cache\dstorage entries=11892 mb=1657",
                r"2026-12-07T21:21:47Z  INFO dstorage store: read dir=C:\Users\<user>\<path> entries=11892 mb=1657",
            ),
            (
                r"title          7952987A, storage C:\Users\Bob\AppData\Local\victory\data\7952987A/storage (2048 MB)",
                r"title          7952987A, storage C:\Users\<user>\<path> (2048 MB)",
            ),
            (
                r"dlss folders C:\Users\Bob\AppData\Local\victory\nvidia-sdk\bin\x64; C:\Users\Bob\AppData\Local\victory\nvidia-sdk, preset M",
                r"dlss folders C:\Users\<user>\<path>; C:\Users\<user>\<path>, preset M",
            ),
            (
                r"# switches: VICTORY_MENU_ARGS=-Exe 'C:\Users\Bob\Games\x\game.exe' -Build release VICTORY_HOME=D:\v VICTORY_DLSS=1",
                r"# switches: VICTORY_MENU_ARGS=-Exe 'C:\Users\<user>\<path>' -Build release VICTORY_HOME=D:\v VICTORY_DLSS=1",
            ),
            (r"A=C:\Users\Bob\b XIAOHU_VSYNC=1", r"A=C:\Users\<user>\<path> XIAOHU_VSYNC=1"),
            (r"C:\Users\Sam Placeholder: access denied", r"C:\Users\<user>: access denied"),
            ("a=/home/x/a b=/home/y/b", "a=/home/<user>/<path> b=/home/<user>/<path>"),
            (r"D:\Profiles\Jane Doe is a folder", r"<user folder> is a folder"),
            ("on Rosebud for Jane", "on <computer> for <user>"),
            (
                r#" WARN xiaohu_hle::spatial_fallback::host: audio: spatial init failed on default endpoint endpoint="Speakers (Bob)" endpoint_id="<unknown>" form_factor=Some(1) failing_step="activate""#,
                r#" WARN xiaohu_hle::spatial_fallback::host: audio: spatial init failed on default endpoint endpoint=<sound device> endpoint_id="<unknown>" form_factor=Some(1) failing_step="activate""#,
            ),
            (
                r"# switches: VICTORY_MENU_ARGS=-Exe 'C:\Users\A''B\Private\game.exe' -Build release VICTORY_DLSS=1",
                r"# switches: VICTORY_MENU_ARGS=-Exe 'C:\Users\<user>\<path>' -Build release VICTORY_DLSS=1",
            ),
            (r"\\?\UNC\Host\Share\folder\file: gone", r"\\?\UNC\<path>: gone"),
            ("host pads: connected: Sam's pad slot=0", "host pads: connected: <pad> slot=0"),
        ] {
            assert_eq!(m.text(line), clean);
        }
        // Not about anybody.
        for line in [
            "data/users/mesh /home/../lib D:\\UsersBackup\\file C:\\Users\\",
            "https://users/log",
            r"loaded E:\Games\Xiaohu\target\release\victory.exe",
            "60.0 fps, 16.6 ms/frame; 3500 draws/frame, dropped 2 and/or 0",
            "2026-12-24T13:35:05.795170Z  INFO fence_serial=12 serial=7 user=Cull programs=1",
            "driver=32.0.16.2147 hash=b99f876b74d4a77f luid=00-01-02",
            "janet, doeskin and rosebuds",
            "an @ alone, a@b, 4@2 and @media",
            r"D:\PROGRA~1\x, about ~1.5 ms, ~2 and ~4",
            r#"audio: spatial init failed on default endpoint endpoint="<unknown>" attempts_since_report=1"#,
            r"\\?\D:\x and \\.\DISPLAY1 and \??\D:\x",
            "host pads: connected: Xbox Series X Controller slot=0",
            "host pads: disconnected: DualSense Wireless Controller slot=1",
            "",
        ] {
            assert_eq!(m.text(line), line);
        }
        assert_eq!(m.text("one\r\ntwo\nthree"), "one\r\ntwo\nthree");
    }

    /// A user called "Max" or "user": the file stays readable, a name that is
    /// written as one goes.
    #[test]
    fn short_and_common_names_do_not_spoil_a_file() {
        let max = mask("Max", "PC", &[]);
        let line = "p95=29.0 max=43.1 MAX_FRAMES=2 maximum on the pc";
        assert_eq!(max.text(line), line);
        assert_eq!(max.text(r"Max's PC, for Max: C:\Users\max\x"), r"<user>'s PC, for <user>: C:\Users\<user>\<path>");
        // The account has the word without its capital, the name it is shown with has it, or nothing has.
        let names = [("owner".to_owned(), Whose::User), ("Owner".to_owned(), Whose::User)];
        assert_eq!(Mask::new(&names, &[]).text("Owner and owner=3"), "<user> and owner=3");
        for name in ["max", "MAX"] {
            assert_eq!(mask(name, "PC", &[]).text("for Max: max=43.1 MAX_FRAMES=2"), "for <user>: max=43.1 MAX_FRAMES=2");
        }
        let user = mask("user", "HOST", &[]);
        assert_eq!(user.text("USER objects 41, user-zero on, host fence"), "USER objects 41, user-zero on, host fence");
        assert_eq!(user.text(r"C:\Users\user\x"), r"C:\Users\<user>\<path>");
        // Two letters, whole words only; one letter is nobody's name.
        let al = mask("al", "K", &[]);
        assert_eq!(al.text("al: total=1 AL k K"), "<user>: total=1 <user> k K");
        assert_eq!(jane().text("Jane_x JANE-y jane.z xJane Jane2"), "<user>_x <user>-y <user>.z xJane Jane2");
    }

    #[test]
    fn names_beyond_ascii_are_found_garbled_too() {
        let maria = mask("M\u{e1}ria Kov\u{e1}\u{10d}", "ROSEBUD", &[]);
        for line in ["for m\u{c1}RIA kov\u{e1}\u{10d}.", "for M\u{c3}\u{a1}ria.", "for M?ria.", "for M\u{fffd}\u{fffd}ria.", "for Kov\u{c3}\u{a1}\u{c4}\u{8d}."] {
            assert_eq!(maria.text(line), "for <user>.", "{line}");
        }
        // Written without spaces around it; other text of that script stays.
        let wang = mask("\u{738b}\u{4f1f}", "ROSEBUD", &[]);
        assert_eq!(wang.text("\u{7528}\u{6237}\u{738b}\u{4f1f}\u{7684}"), "\u{7528}\u{6237}<user>\u{7684}");
        assert_eq!(wang.text("\u{62d2}\u{7edd}\u{8bbf}\u{95ee} ???"), "\u{62d2}\u{7edd}\u{8bbf}\u{95ee} ???");
        // A long name in other letters has no short form of ours: numbers and other folders' stay.
        let ivan = mask("\u{418}\u{432}\u{430}\u{43d} \u{41f}\u{435}\u{442}\u{440}\u{43e}\u{432}", "ROSEBUD", &[]);
        for line in [r"D:\PROGRA~1\x", "about ~1.5 ms, ~2, ~3 and ~4"] {
            assert_eq!(ivan.text(line), line);
        }
        assert_eq!(ivan.text("for \u{418}\u{432}\u{430}\u{43d}"), "for <user>");
    }

    #[test]
    fn this_pc_has_names() {
        let names = own_names();
        #[cfg(windows)]
        assert!(names.iter().any(|(_, w)| *w == Whose::User) && names.iter().any(|(_, w)| *w == Whose::Computer));
        for (name, _) in names.iter().filter(|(n, _)| n.chars().count() >= 4) {
            let m = Mask::new(&names, &[]);
            let line = format!("x {name} y");
            if m.names.iter().any(|n| n.text == *name && !n.as_written) {
                assert!(!m.text(&line).contains(name.as_str()));
            }
        }
    }
}
