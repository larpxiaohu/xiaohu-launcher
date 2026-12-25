//! Achievement progress, recorded on this PC.
//!
//! Offline there is no service to take it, but before each progress update
//! for `achievements.xboxlive.com` the title asks for that request's token
//! (`XUserGetTokenAndSignatureAsync`, `modules::xuser`), which hands the
//! layer the request's method, URL and body. When the request is that
//! update, the numeric id and percentage of each achievement in the body are
//! kept, the highest per id, in `achievements.txt` beside the title's
//! `settings.ini`. Nothing else is read or kept: no names, no network, and
//! the token request still fails exactly as before.
//!
//! The data folder is per title (`<data>/<TITLE ID>/`, `apps/xiaohu/src/run.rs`)
//! and a title reports its achievements under its one service config id, so
//! the achievement id alone is the key.
//!
//! The file is a line per achievement, `<id> <percent>` (tab-separated when
//! written), after a `#` comment. With `XIAOHU_ACHIEVEMENTS_FILE=1` a worker
//! merges pending maxima under a file lock and replaces the file on increases.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The file's name, beside `settings.ini` (`runtime::Title::achievements_file`).
pub(crate) const FILE: &str = "achievements.txt";

/// The largest body read; the title's updates are under 200 bytes.
pub(crate) const MAX_BODY: usize = 64 << 10;

/// The most achievements kept; a title has tens of them.
const MAX_IDS: usize = 1024;

/// The deepest JSON nesting read; the update body has three levels.
const MAX_DEPTH: usize = 16;

const HEADER: &str =
    "# xiaohu achievement progress: <id>\\t<percent>, the highest the title reported\n";

/// Progress by id, each percentage 0 to 100.
pub(crate) type Progress = BTreeMap<u32, u8>;

/// Whether a URL is the achievements progress update,
/// `https://achievements.xboxlive.com/users/<user>/achievements/<scid>/update`:
/// the scheme and host in any case, an optional `:443`, the path exactly,
/// no query or fragment.
pub(crate) fn is_endpoint(url: &str) -> bool {
    let Some(rest) = url
        .get(..8)
        .filter(|s| s.eq_ignore_ascii_case("https://"))
        .and_then(|_| url.get(8..))
    else {
        return false;
    };
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let host = authority.strip_suffix(":443").unwrap_or(authority);
    if !host.eq_ignore_ascii_case("achievements.xboxlive.com") || path.contains(['?', '#']) {
        return false;
    }
    let Some(user_and_scid) = path.strip_prefix("/users/") else {
        return false;
    };
    let Some((user, scid_and_suffix)) = user_and_scid.split_once("/achievements/") else {
        return false;
    };
    let Some(scid) = scid_and_suffix.strip_suffix("/update") else {
        return false;
    };
    !user.is_empty() && !user.contains('/') && !scid.is_empty() && !scid.contains('/')
}

/// Whether a token request is the achievements progress update: `POST` to
/// [`is_endpoint`].
pub(crate) fn is_update(method: &str, url: &str) -> bool {
    method == "POST" && is_endpoint(url)
}

/// A JSON value, as much of it as the update body needs.
#[derive(Debug)]
enum Json {
    Null,
    Bool,
    /// The value, and whether it was written as a whole number.
    Num(f64, bool),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    /// An object's first value for `key`.
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(fields) => fields.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
}

/// Strict JSON (RFC 8259) of a whole text; None for anything malformed,
/// trailing, or nested deeper than [`MAX_DEPTH`].
fn parse_json(text: &str) -> Option<Json> {
    let mut p = Parser {
        b: text.as_bytes(),
        i: 0,
    };
    let value = p.value(0)?;
    p.space();
    (p.i == p.b.len()).then_some(value)
}

struct Parser<'a> {
    b: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }

    fn space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.i += 1;
        }
    }

    fn eat(&mut self, word: &[u8]) -> Option<()> {
        let end = self.i.checked_add(word.len())?;
        (self.b.get(self.i..end)? == word).then(|| self.i = end)
    }

    fn value(&mut self, depth: usize) -> Option<Json> {
        if depth > MAX_DEPTH {
            return None;
        }
        self.space();
        match self.peek()? {
            b'{' => self.object(depth),
            b'[' => self.array(depth),
            b'"' => self.string().map(Json::Str),
            b't' => self.eat(b"true").map(|()| Json::Bool),
            b'f' => self.eat(b"false").map(|()| Json::Bool),
            b'n' => self.eat(b"null").map(|()| Json::Null),
            b'-' | b'0'..=b'9' => self.number(),
            _ => None,
        }
    }

    fn object(&mut self, depth: usize) -> Option<Json> {
        self.i += 1;
        let mut fields = Vec::new();
        self.space();
        if self.peek()? == b'}' {
            self.i += 1;
            return Some(Json::Obj(fields));
        }
        loop {
            self.space();
            let key = self.string()?;
            self.space();
            self.eat(b":")?;
            fields.push((key, self.value(depth + 1)?));
            self.space();
            match self.peek()? {
                b',' => self.i += 1,
                b'}' => {
                    self.i += 1;
                    return Some(Json::Obj(fields));
                }
                _ => return None,
            }
        }
    }

    fn array(&mut self, depth: usize) -> Option<Json> {
        self.i += 1;
        let mut items = Vec::new();
        self.space();
        if self.peek()? == b']' {
            self.i += 1;
            return Some(Json::Arr(items));
        }
        loop {
            items.push(self.value(depth + 1)?);
            self.space();
            match self.peek()? {
                b',' => self.i += 1,
                b']' => {
                    self.i += 1;
                    return Some(Json::Arr(items));
                }
                _ => return None,
            }
        }
    }

    fn string(&mut self) -> Option<String> {
        if self.peek()? != b'"' {
            return None;
        }
        self.i += 1;
        let mut out = String::new();
        loop {
            let start = self.i;
            while !matches!(self.peek()?, b'"' | b'\\' | 0..0x20) {
                self.i += 1;
            }
            // The input is a `str` and the stop bytes are ASCII.
            out.push_str(std::str::from_utf8(&self.b[start..self.i]).ok()?);
            match self.peek()? {
                b'"' => {
                    self.i += 1;
                    return Some(out);
                }
                b'\\' => {
                    self.i += 1;
                    let c = match self.peek()? {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            self.i += 1;
                            let unit = self.hex4()?;
                            self.i -= 1;
                            char::from_u32(u32::from(unit)).unwrap_or('\u{FFFD}')
                        }
                        _ => return None,
                    };
                    self.i += 1;
                    out.push(c);
                }
                _ => return None,
            }
        }
    }

    /// Four hex digits; a lone surrogate half is kept as U+FFFD by the caller.
    fn hex4(&mut self) -> Option<u16> {
        let digits = std::str::from_utf8(self.b.get(self.i..self.i.checked_add(4)?)?).ok()?;
        if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        self.i += 4;
        u16::from_str_radix(digits, 16).ok()
    }

    fn number(&mut self) -> Option<Json> {
        let start = self.i;
        let digits = |p: &mut Self| {
            let from = p.i;
            while matches!(p.peek(), Some(b'0'..=b'9')) {
                p.i += 1;
            }
            p.i > from
        };
        if self.peek() == Some(b'-') {
            self.i += 1;
        }
        if self.peek() == Some(b'0') {
            self.i += 1;
        } else if !digits(self) {
            return None;
        }
        let mut whole = true;
        if self.peek() == Some(b'.') {
            self.i += 1;
            whole = false;
            if !digits(self) {
                return None;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.i += 1;
            whole = false;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.i += 1;
            }
            if !digits(self) {
                return None;
            }
        }
        let text = std::str::from_utf8(&self.b[start..self.i]).ok()?;
        Some(Json::Num(text.parse().ok()?, whole))
    }
}

/// An achievement id: a whole number from 0 to `u32::MAX`, or a string of
/// only its digits (`"12"`).
fn id_of(value: &Json) -> Option<u32> {
    match value {
        Json::Str(s) if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) => s.parse().ok(),
        Json::Num(n, true) if *n >= 0.0 && *n <= f64::from(u32::MAX) => Some(*n as u32),
        _ => None,
    }
}

/// A percentage, 0 to 100 (more is 100, a fraction is dropped): a number
/// that is not negative, or a string of only digits.
fn percent_of(value: &Json) -> Option<u8> {
    let n = match value {
        Json::Num(n, _) => *n,
        Json::Str(s) if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) => s.parse().ok()?,
        _ => return None,
    };
    (n.is_finite() && n >= 0.0).then(|| n.min(100.0) as u8)
}

/// The progress in an update body,
/// `{"action":"progressUpdate",...,"achievements":[{"id":"3","percentComplete":100}]}`.
/// None for a body that is too large, not UTF-8, not strict JSON, or has no
/// top-level `achievements` array. An item without a valid id and
/// percentage is skipped; the same id twice keeps the higher percentage.
pub(crate) fn parse_update(body: &[u8]) -> Option<Progress> {
    if body.len() > MAX_BODY {
        return None;
    }
    // A C string's terminator, when the size counts it.
    let body = body.strip_suffix(b"\0").unwrap_or(body);
    let json = parse_json(std::str::from_utf8(body).ok()?)?;
    let Json::Arr(items) = json.get("achievements")? else {
        return None;
    };
    let mut out = Progress::new();
    for item in items {
        let (Some(id), Some(percent)) = (
            item.get("id").and_then(id_of),
            item.get("percentComplete").and_then(percent_of),
        ) else {
            continue;
        };
        raise(&mut out, id, percent);
    }
    Some(out)
}

/// Keeps the higher percentage for `id`; whether it went up. A new id past
/// [`MAX_IDS`] is not kept.
fn raise(kept: &mut Progress, id: u32, percent: u8) -> bool {
    if let Some(at) = kept.get_mut(&id) {
        let up = percent > *at;
        if up {
            *at = percent;
        }
        return up;
    }
    if kept.len() >= MAX_IDS {
        return false;
    }
    kept.insert(id, percent);
    true
}

/// A progress file's text and how many lines were not understood: lines of
/// `<id> <percent>` (any spaces or tabs), `#` comments and blank lines
/// skipped. None when it has lines and none of them is valid, so that such a
/// file is never written over.
pub(crate) fn parse_file(text: &str) -> Option<(Progress, usize)> {
    let mut out = Progress::new();
    let (mut lines, mut skipped) = (0, 0);
    for line in text.trim_start_matches('\u{FEFF}').lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        lines += 1;
        let mut f = line.split_whitespace();
        let (Some(id), Some(percent), None) = (
            f.next().and_then(|t| t.parse::<u32>().ok()),
            f.next().and_then(|t| t.parse::<u32>().ok()),
            f.next(),
        ) else {
            skipped += 1;
            continue;
        };
        raise(&mut out, id, percent.min(100) as u8);
    }
    (lines == 0 || !out.is_empty()).then_some((out, skipped))
}

/// The file's text for `progress`.
pub(crate) fn format_file(progress: &Progress) -> String {
    let mut out = String::from(HEADER);
    for (id, percent) in progress {
        out.push_str(&format!("{id}\t{percent}\n"));
    }
    out
}

/// Merges `update` into `kept`; the ids that went up, with their new value.
pub(crate) fn merge(kept: &mut Progress, update: &Progress) -> Vec<(u32, u8)> {
    update
        .iter()
        .filter(|&(&id, &percent)| raise(kept, id, percent))
        .map(|(&id, &percent)| (id, percent))
        .collect()
}

/// Reads a progress file: missing is empty; UTF-16 by its byte order mark
/// or UTF-8, as the settings are read. An error for a file that cannot be
/// read or has no valid line.
pub(crate) fn read_file(path: &Path) -> std::io::Result<Progress> {
    use xiaohu_core::host_files::{SHORT_WAITS_MS, read_held};
    let bytes = match read_held(path, SHORT_WAITS_MS) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Progress::new()),
        Err(e) => return Err(e),
    };
    let text = crate::modules::gameinput::mouse::decode_controls(&bytes);
    let (progress, skipped) = parse_file(&text)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "no valid line"))?;
    if skipped > 0 {
        tracing::warn!(path = %path.display(), skipped, "achievements: lines not understood, dropped at the next write");
    }
    Ok(progress)
}

/// Writes `progress` to `path` whole: to a file beside it, flushed and then
/// renamed over it, so that a crash or a power cut leaves the old file or the new.
pub(crate) fn write_file(path: &Path, progress: &Progress) -> std::io::Result<()> {
    if let Some(dir) = path.parent()
        && !dir.as_os_str().is_empty()
    {
        std::fs::create_dir_all(dir)?;
    }
    crate::settings::save_ini_with(path, &format_file(progress), |new, path| std::fs::rename(new, path))
}

pub(crate) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        xiaohu_core::config::flag_on_default_off(
            std::env::var_os("XIAOHU_ACHIEVEMENTS_FILE").as_deref(),
        )
    })
}

struct Queue {
    pending: Progress,
    accepting: bool,
    lock_deadline: Option<Instant>,
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue {
    pending: Progress::new(),
    accepting: false,
    lock_deadline: None,
});
static READY: Condvar = Condvar::new();
static WORKER: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

/// Joins the background recorder when the runner returns.
pub struct Recording(());

impl Drop for Recording {
    fn drop(&mut self) {
        finish();
    }
}

/// Start recording just before the title thread starts.
pub fn start() -> Option<Recording> {
    if !enabled() {
        return None;
    }
    let title = crate::runtime::title();
    if title.storage.as_os_str().is_empty() {
        return None;
    }
    start_writer(title.achievements_file())
}

fn start_writer(path: std::path::PathBuf) -> Option<Recording> {
    let mut worker = WORKER.lock().unwrap_or_else(|e| e.into_inner());
    if worker.is_some() {
        return None;
    }
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    match std::thread::Builder::new()
        .name("achievements".into())
        .spawn(move || writer(&path))
    {
        Ok(handle) => {
            *worker = Some(handle);
            queue.accepting = true;
            queue.lock_deadline = None;
            Some(Recording(()))
        }
        Err(e) => {
            tracing::warn!(%e, "could not start achievement recorder");
            None
        }
    }
}

pub(crate) fn finish() {
    let mut worker = WORKER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(handle) = worker.take() {
        let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        queue.accepting = false;
        queue.lock_deadline = Some(Instant::now() + Duration::from_millis(250));
        drop(queue);
        READY.notify_one();
        if handle.join().is_err() {
            tracing::warn!("achievement writer panicked");
        }
    }
}

/// Coalesce pending increases while the caller still owns the request body.
pub(crate) fn noted_update(body: &[u8]) {
    if let Some(update) = parse_update(body) {
        let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if queue.accepting {
            for (id, percent) in update {
                raise(&mut queue.pending, id, percent);
            }
            READY.notify_one();
        }
    }
}

fn writer(path: &Path) {
    let mut unsaved = Progress::new();
    loop {
        let queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        let mut queue = READY
            .wait_while(queue, |q| q.accepting && q.pending.is_empty())
            .unwrap_or_else(|e| e.into_inner());
        let closing = !queue.accepting;
        let pending = std::mem::take(&mut queue.pending);
        drop(queue);

        for (id, percent) in pending {
            raise(&mut unsaved, id, percent);
        }
        if !unsaved.is_empty() {
            match save(path, &unsaved, || {
                QUEUE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .lock_deadline
            }) {
                Ok(()) => unsaved.clear(),
                Err(e) => tracing::warn!(%e, path = %path.display(), "could not save achievements"),
            }
        }
        if closing {
            if !unsaved.is_empty() {
                tracing::warn!(
                    count = unsaved.len(),
                    "achievement recorder stopped with unsaved progress"
                );
            }
            return;
        }
    }
}

fn save(
    path: &Path,
    update: &Progress,
    deadline: impl Fn() -> Option<Instant>,
) -> std::io::Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    // A suspended peer must not keep finish() waiting for the writer forever.
    let _lock = loop {
        match crate::playtime::lock_total(path, false) {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if deadline().is_some_and(|end| Instant::now() >= end) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "achievements.lock is busy",
                    ));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            result => break result?,
        }
    };
    let mut progress = read_file(path)?;
    let raised = merge(&mut progress, update);
    if !raised.is_empty() {
        write_file(path, &progress)?;
        for (id, percent) in raised {
            if percent == 100 {
                tracing::info!(id, "achievement unlocked");
            } else {
                tracing::debug!(id, percent, "achievement progress");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As the title sends it (the user and service ids changed).
    const URL: &str = "https://achievements.xboxlive.com/users/xuid(1234)/achievements/00000000-0000-0000-0000-000000000000/update";

    fn p(pairs: &[(u32, u8)]) -> Progress {
        pairs.iter().copied().collect()
    }

    #[test]
    fn only_post_to_the_update_endpoint() {
        assert!(is_update("POST", URL));
        assert!(is_update(
            "POST",
            &URL.replace(
                "https://achievements.xboxlive.com",
                "HTTPS://Achievements.XboxLive.com"
            )
        ));
        assert!(is_update("POST", &URL.replace(".com/", ".com:443/")));
        assert!(!is_update("GET", URL));
        assert!(!is_update("post", URL));
        assert!(!is_update("", URL));
        assert!(!is_update("POST", &format!("{URL}?x=1")));
        assert!(!is_update("POST", &format!("{URL}#x")));
        assert!(!is_update("POST", &URL.replace("/update", "/UPDATE")));
        assert!(!is_update("POST", &URL.replace("https", "http")));
        assert!(!is_update("POST", &URL.replace("/update", "/update/more")));
        assert!(!is_update("POST", &URL.replace("/update", "")));
        assert!(!is_update("POST", &URL.replace(".com/", ".com:8443/")));
        assert!(!is_update(
            "POST",
            &URL.replace(
                "achievements.xboxlive.com",
                "achievements.xboxlive.com.evil.example"
            )
        ));
        assert!(!is_update(
            "POST",
            "https://evil.example/achievements.xboxlive.com/users/x/achievements/y/update"
        ));
        assert!(!is_update(
            "POST",
            "https://userpresence.xboxlive.com/users/x/achievements/y/update"
        ));
        assert!(!is_update(
            "POST",
            "https://achievements.xboxlive.com/users//achievements/y/update"
        ));
        assert!(!is_update("POST", ""));
        assert!(!is_update("POST", "https:/"));
        assert!(!is_update("POST", "https://é"));
        assert!(!is_update(
            "POST",
            &URL.replace("xuid(1234)", "xuid(1234)/extra")
        ));
        assert!(!is_update("POST", &URL.replace("/update", "/extra/update")));
    }

    #[test]
    fn the_title_body() {
        let body = br#"{"action":"progressUpdate","serviceConfigId":"00000000-0000-0000-0000-000000000000","titleId":1,"userId":"1234","achievements":[{"id":"3","percentComplete":100}]}"#;
        assert_eq!(parse_update(body), Some(p(&[(3, 100)])));
    }

    #[test]
    fn a_counted_terminator_is_dropped() {
        let body = b"{\"achievements\":[{\"id\":\"3\",\"percentComplete\":100}]}\0";
        assert_eq!(parse_update(body), Some(p(&[(3, 100)])));
    }

    #[test]
    fn spaces_numbers_order_and_several() {
        let body = b"{ \"achievements\" : [ { \"percentComplete\" : 40 , \"id\" : 12 },\n{\"id\":\"7\",\"percentComplete\":\"100\"} ] }";
        assert_eq!(parse_update(body), Some(p(&[(7, 100), (12, 40)])));
    }

    #[test]
    fn other_ids_and_nested_keys_are_not_achievements() {
        let body = br#"{"achievements":[{"userId":"9","titleId":5,"percentComplete":100}]}"#;
        assert_eq!(parse_update(body), Some(Progress::new()));
        let body = br#"{"x":{"achievements":[{"id":"1","percentComplete":100}]}}"#;
        assert_eq!(parse_update(body), None);
        let body = br#"{"note":"a } ] { \" \u00e9 achievements","achievements":[{"id":"1","x":{"id":"99","percentComplete":5},"s":"}{]","percentComplete":100},{"id":"2","percentComplete":50}]}"#;
        assert_eq!(parse_update(body), Some(p(&[(1, 100), (2, 50)])));
    }

    #[test]
    fn bad_items_are_skipped_and_percent_clamped() {
        let body = br#"{"achievements":[
            {"id":"x","percentComplete":100},{"id":"-1","percentComplete":100},
            {"id":"99999999999","percentComplete":100},{"id":"4"},{"id":"3 abc","percentComplete":100},
            {"id":"3,5","percentComplete":100},{"id":3.5,"percentComplete":100},{"id":"","percentComplete":100},
            {"id":"10","percentComplete":-5},{"id":"11","percentComplete":"50.5"},{"id":"12","percentComplete":true},
            {"id":"5","percentComplete":250},{"id":"6","percentComplete":99.9},{"id": 9 ,"percentComplete":1e2},
            {"id":"13","percentComplete":1e400},{"id":"14","percentComplete":100e-2},[1],"x",null
        ]}"#;
        assert_eq!(
            parse_update(body),
            Some(p(&[(5, 100), (6, 99), (9, 100), (14, 1)]))
        );
    }

    #[test]
    fn same_id_keeps_the_higher_percent() {
        let body = br#"{"achievements":[{"id":"8","percentComplete":100},{"id":"8","percentComplete":30}]}"#;
        assert_eq!(parse_update(body), Some(p(&[(8, 100)])));
    }

    #[test]
    fn malformed_and_oversized_bodies_are_refused() {
        for body in [
            &br#"{"achievements":[{"id":"1","percentComplete":100},{"id":"2","perc"#[..],
            br#"{"achievements":[{"id":"1","percentComplete":100}}"#,
            br#"{"achievements":[{"id":"1","percentComplete":100}]"#,
            br#"{"achievements":[{"id":"1","percentComplete":100}]} x"#,
            br#"{"achievements":[{"id":"1","percentComplete":100},]}"#,
            br#"{"achievements":[{"id":"1","percentComplete":01}]}"#,
            br#"{"achievements":[{"id":"1","percentComplete":100}],}"#,
            br#"{'achievements':[]}"#,
            br#"{"achievements":"[{\"id\":1}]"}"#,
            br#"{"other":[{"id":"1","percentComplete":100}]}"#,
            br#"[{"achievements":[]}]"#,
            b"{\"achievements\":[],\"s\":\"a\x01\"}",
            b"{\"achievements\":[],\"s\":\"\\x\"}",
            b"{\"achievements\":[],\"s\":\"\\u12\"}",
            b"{\"achievements\":[\xff]}",
            b"",
            b"{\"achievements\"",
        ] {
            assert_eq!(
                parse_update(body),
                None,
                "{}",
                String::from_utf8_lossy(body)
            );
        }
        assert_eq!(
            parse_update(br#"{"achievements":[]}"#),
            Some(Progress::new())
        );
        let deep = format!(
            r#"{{"achievements":[],"x":{}{}}}"#,
            "[".repeat(100),
            "]".repeat(100)
        );
        assert_eq!(parse_update(deep.as_bytes()), None);
        let mut big = br#"{"achievements":[{"id":"1","percentComplete":100}],"pad":""#.to_vec();
        big.resize(MAX_BODY, b' ');
        big.extend_from_slice(b"\"}");
        assert_eq!(parse_update(&big), None);
    }

    #[test]
    fn ids_are_bounded() {
        let items: Vec<String> = (0..MAX_IDS as u32 + 10)
            .map(|i| format!(r#"{{"id":{i},"percentComplete":1}}"#))
            .collect();
        let body = format!(r#"{{"achievements":[{}]}}"#, items.join(","));
        assert!(body.len() <= MAX_BODY);
        assert_eq!(
            parse_update(body.as_bytes()).map(|u| u.len()),
            Some(MAX_IDS)
        );
    }

    #[test]
    fn merge_keeps_the_maximum() {
        let mut kept = p(&[(1, 40), (2, 100)]);
        assert_eq!(merge(&mut kept, &p(&[(1, 30), (2, 50)])), vec![]);
        assert_eq!(kept, p(&[(1, 40), (2, 100)]));
        assert_eq!(
            merge(&mut kept, &p(&[(1, 100), (3, 0), (4, 7)])),
            vec![(1, 100), (3, 0), (4, 7)]
        );
        assert_eq!(kept, p(&[(1, 100), (2, 100), (3, 0), (4, 7)]));
    }

    #[test]
    fn file_round_trip_and_hand_edits() {
        let kept = p(&[(3, 100), (12, 40)]);
        let text = format_file(&kept);
        assert!(text.starts_with('#'));
        assert!(text.ends_with("3\t100\n12\t40\n"));
        assert_eq!(parse_file(&text), Some((kept, 0)));
        let edited = "\u{FEFF}# x\r\n3 50\r\n\njunk\n3\t90\n4\n5  300\n6\t-1\n7 1 2\n";
        assert_eq!(parse_file(edited), Some((p(&[(3, 90), (5, 100)]), 4)));
        assert_eq!(parse_file(""), Some((Progress::new(), 0)));
        assert_eq!(parse_file("# only a note\n\n"), Some((Progress::new(), 0)));
        assert_eq!(parse_file("junk\nmore junk\n"), None);
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "xiaohu-achievements-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ))
    }

    #[test]
    fn file_write_and_read() {
        let dir = temp_dir("rw");
        let path = dir.join("sub").join(FILE);
        assert_eq!(read_file(&path).unwrap(), Progress::new());
        write_file(&path, &p(&[(1, 40)])).unwrap();
        write_file(&path, &p(&[(1, 100), (2, 5)])).unwrap();
        assert_eq!(read_file(&path).unwrap(), p(&[(1, 100), (2, 5)]));
        let leftovers = std::fs::read_dir(path.parent().unwrap()).unwrap().count();
        assert_eq!(leftovers, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_file_held_for_a_moment_is_read_and_written() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let dir = temp_dir("held");
        let path = dir.join(FILE);
        write_file(&path, &p(&[(1, 40)])).unwrap();
        let held_for_a_moment = || {
            let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                drop(held);
            })
        };
        let release = held_for_a_moment();
        assert_eq!(read_file(&path).unwrap(), p(&[(1, 40)]));
        release.join().unwrap();
        let release = held_for_a_moment();
        write_file(&path, &p(&[(1, 100)])).unwrap();
        release.join().unwrap();
        assert_eq!(read_file(&path).unwrap(), p(&[(1, 100)]));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn recorder_accepts_updates_while_another_writer_holds_the_lock_and_drains_at_exit() {
        let dir = temp_dir("drain");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE);
        let lock = crate::playtime::lock_total(&path, true).unwrap();
        let recorder = start_writer(path.clone()).unwrap();
        noted_update(br#"{"achievements":[{"id":"7","percentComplete":60}]}"#);
        noted_update(br#"{"achievements":[{"id":"7","percentComplete":20}]}"#);
        drop(lock);
        drop(recorder);
        assert_eq!(read_file(&path).unwrap(), p(&[(7, 60)]));
        // Exercise the same singleton again, with the peer still locked through shutdown.
        let lock = crate::playtime::lock_total(&path, true).unwrap();
        let recorder = start_writer(path.clone()).unwrap();
        noted_update(br#"{"achievements":[{"id":"8","percentComplete":90}]}"#);
        let (done, finished) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            drop(recorder);
            let _ = done.send(());
        });
        let result = finished.recv_timeout(std::time::Duration::from_secs(5));
        drop(lock);
        worker.join().unwrap();
        result.expect("finish returned while the peer still held the lock");
        assert_eq!(read_file(&path).unwrap(), p(&[(7, 60)]));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn competing_writers_keep_both_updates_and_highest_percentage() {
        let dir = temp_dir("shared");
        let path = dir.join(FILE);
        let ready = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for (id, percent) in [(2, 90), (3, 10)] {
                let (ready, path) = (&ready, &path);
                scope.spawn(move || {
                    ready.wait();
                    save(path, &p(&[(1, percent), (id, 100)]), || None).unwrap();
                });
            }
        });
        assert_eq!(read_file(&path).unwrap(), p(&[(1, 90), (2, 100), (3, 100)]));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_utf16_file_is_read_and_a_garbled_one_refused() {
        let dir = temp_dir("utf16");
        let path = dir.join(FILE);
        std::fs::create_dir_all(&dir).unwrap();
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend("3\t100\r\n".encode_utf16().flat_map(u16::to_le_bytes));
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(read_file(&path).unwrap(), p(&[(3, 100)]));
        std::fs::write(&path, b"\x00\x01garbage\n").unwrap();
        assert!(read_file(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
