//! Skipping the title's Bink movies (`XIAOHU_SKIP_BINK`, `XIAOHU_SKIP_INTRO`).
//! The title's own Bink DLL stays loaded and opens every movie as before, but a
//! movie that is skipped is put on its last frame before its first one is shown
//! and no frame of it is decoded, so the title's own end-of-movie check ends it
//! at once. `XIAOHU_SKIP_BINK` is off unless asked for: `1` skips the movies
//! that do not loop (logos, intros), `all` those that loop too (menu
//! backgrounds, which then stay dark; one of these never ends, so `BinkWait`
//! holds the title to its frame rate). `XIAOHU_SKIP_INTRO` (`auto` by default,
//! or `on` / `1` / `off` / `0`) skips only the opening intro, straight to the
//! menu: `auto` plays it on the first start and skips it once any file exists
//! in the title's `saves` folder of the data directory in use. The title opens
//! its movies from memory, so no name reaches the DLL, and the intro is the
//! first movie, skipped only when it is non-looping, has no read error, and its
//! size and length are the intro's ([`INTRO`]); no later movie is skipped.
//!
//! Only the exports a player loop calls on an open movie are wrapped; they
//! all take the movie first and at most three integer or pointer arguments,
//! so a wrapper passes all four argument registers on unchanged. Opening,
//! frame buffers, sound and the decoding threads go straight to the DLL.
//! Each movie is classified once, on the first of these calls, when its
//! looping flag is final (`BinkSetWillLoop` may change it after opening). Cached
//! hits only read the decision; terminal frame fields are initialized on insert.
//!
//! Imports bound by the loader are wrapped ([`SkipMovies`]): those of the
//! executable and its DLLs at startup (beneath the FidelityFX interposer,
//! which only looks at its own DLL), and those of DLLs the title loads
//! later; a Bink export looked up with `GetProcAddress` is not.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant};

use xiaohu_loader::{ImportResolver, Provenance, Resolution};
use xiaohu_pe::ImportSymbol;

/// Whether the title's opening 4K intro movie is skipped (`XIAOHU_SKIP_INTRO`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IntroSetting {
    /// Play on the first start; skip once the title's `saves` folder holds any file.
    #[default]
    Auto,
    /// Always skip the intro movie.
    On,
    /// Never skip the intro movie.
    Off,
}

/// Which movies are skipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Mode {
    Off,
    /// Movies that play once.
    NotLooping,
    All,
    /// Only the intro.
    Intro,
}

/// The intro's width, height and frame count; the title's other movies are
/// 1920x1080.
const INTRO: (u32, u32, u32) = (3840, 2160, 450);
/// Maximum directory depth when scanning the title's `saves` folder.
const MAX_SAVES_SCAN_DEPTH: usize = 16;
/// Whether the first movie has been looked at ([`Mode::Intro`]).
static FIRST_SEEN: AtomicBool = AtomicBool::new(false);
/// Resolved startup movie-skip mode.
static RESOLVED_MODE: OnceLock<Mode> = OnceLock::new();

/// `XIAOHU_SKIP_BINK` (`0`, `1` or `all`), as [`xiaohu_core::switch::word`]
/// reads it.
fn parse_mode(value: Option<&OsStr>) -> Mode {
    match xiaohu_core::switch::word_in("XIAOHU_SKIP_BINK", value, &["0", "1", "all"]) {
        Some("1") => Mode::NotLooping,
        Some("all") => Mode::All,
        _ => Mode::Off,
    }
}

/// Parses one `skip_intro` value (`auto`/`default`, `on`/`1`/`true`/`yes`,
/// `off`/`0`/`false`/`no`), stripping surrounding spaces and one pair of
/// double quotes. Returns `None` for empty or unrecognized text.
pub fn parse_intro_setting(raw: &str) -> Option<IntroSetting> {
    let text = xiaohu_core::switch::unquoted(raw);
    if text.is_empty() {
        return None;
    }
    if text.eq_ignore_ascii_case("auto") || text.eq_ignore_ascii_case("default") {
        return Some(IntroSetting::Auto);
    }
    match xiaohu_core::switch::on_off(text) {
        Some(true) => Some(IntroSetting::On),
        Some(false) => Some(IntroSetting::Off),
        None => None,
    }
}

fn is_non_blank(value: &OsStr) -> bool {
    value
        .to_str()
        .is_none_or(|s| !xiaohu_core::switch::unquoted(s).is_empty())
}

fn parse_intro_env_value(name: &str, raw: &OsStr) -> IntroSetting {
    let Some(text) = raw.to_str() else {
        tracing::warn!("{name}: {raw:?} is not Unicode text, using auto; use auto, on or off");
        return IntroSetting::Auto;
    };
    match parse_intro_setting(text) {
        Some(setting) => setting,
        None => {
            tracing::warn!("{name}: {raw:?} is not auto, on or off, using auto");
            IntroSetting::Auto
        }
    }
}

fn resolve_intro_setting_in(
    primary_name: &str,
    primary: Option<&OsStr>,
    alias_name: &str,
    alias: Option<&OsStr>,
    ini_value: Option<&str>,
) -> IntroSetting {
    if let Some(value) = primary.filter(|v| is_non_blank(v)) {
        return parse_intro_env_value(primary_name, value);
    }
    if let Some(value) = alias.filter(|v| is_non_blank(v)) {
        return parse_intro_env_value(alias_name, value);
    }
    if let Some(text) = ini_value.filter(|s| !xiaohu_core::switch::unquoted(s).is_empty()) {
        return match parse_intro_setting(text) {
            Some(setting) => setting,
            None => {
                tracing::warn!("settings: skip_intro={text:?} is not auto, on or off, using auto");
                IntroSetting::Auto
            }
        };
    }
    IntroSetting::Auto
}

/// Returns `Ok(true)` if `dir` (the title's `saves` folder) holds a saved
/// game: a file of a slot's container (`SARC*`). The title's profile and
/// settings containers lie there too, before anything was ever saved, and
/// do not count. `Ok(false)` when the folder is missing or has none, and `Err` when reading the folder (or a subdirectory with no file
/// found elsewhere) fails.
fn saves_dir_has_slot(dir: &Path) -> std::io::Result<bool> {
    if dir.as_os_str().is_empty() {
        return Ok(false);
    }
    saves_dir_has_slot_depth(dir, 0, false)
}

fn saves_dir_has_slot_depth(dir: &Path, depth: usize, in_slot: bool) -> std::io::Result<bool> {
    if depth > MAX_SAVES_SCAN_DEPTH {
        return Ok(false);
    }
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    let mut first_err: Option<std::io::Error> = None;
    for entry in rd {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                first_err.get_or_insert(e);
                continue;
            }
        };
        let ft = match entry.file_type() {
            Ok(ft) => ft,
            Err(e) => {
                first_err.get_or_insert(e);
                continue;
            }
        };
        if ft.is_file() && in_slot {
            return Ok(true);
        }
        if ft.is_dir() {
            let slot = in_slot || entry.file_name().to_string_lossy().starts_with("SARC");
            match saves_dir_has_slot_depth(&entry.path(), depth + 1, slot) {
                Ok(true) => return Ok(true),
                Ok(false) => {}
                Err(e) => {
                    first_err.get_or_insert(e);
                }
            }
        }
    }
    match first_err {
        Some(e) => Err(e),
        None => Ok(false),
    }
}

/// Decides whether to skip the intro movie for `setting` and `saves_dir`.
/// Unreadable folders in `Auto` mode fall back to playing the movie.
fn should_skip_intro_with(
    setting: IntroSetting,
    saves_dir: &Path,
    check_saves: impl FnOnce(&Path) -> std::io::Result<bool>,
) -> bool {
    match setting {
        IntroSetting::On => true,
        IntroSetting::Off => false,
        IntroSetting::Auto => match check_saves(saves_dir) {
            Ok(has_save) => has_save,
            Err(error) => {
                tracing::warn!(
                    path = %saves_dir.display(),
                    %error,
                    "skip_intro: could not read saves folder; playing intro movie"
                );
                false
            }
        },
    }
}

fn resolve_mode_with(
    skip_bink: Option<&OsStr>,
    skip_intro_primary: Option<&OsStr>,
    skip_intro_alias: Option<&OsStr>,
    ini_value: Option<&str>,
    saves_dir: &Path,
    check_saves: impl FnOnce(&Path) -> std::io::Result<bool>,
) -> (Mode, IntroSetting) {
    let bink_mode = parse_mode(skip_bink);
    if bink_mode != Mode::Off {
        return (bink_mode, IntroSetting::Auto);
    }
    let intro_setting = resolve_intro_setting_in(
        "XIAOHU_SKIP_INTRO",
        skip_intro_primary,
        "VICTORY_SKIP_INTRO",
        skip_intro_alias,
        ini_value,
    );
    let mode = if should_skip_intro_with(intro_setting, saves_dir, check_saves) {
        Mode::Intro
    } else {
        Mode::Off
    };
    (mode, intro_setting)
}

fn resolve_mode_from_env(ini_value: Option<&str>, saves_dir: &Path) -> Mode {
    let skip_bink = std::env::var_os("XIAOHU_SKIP_BINK")
        .or_else(|| std::env::var_os("VICTORY_SKIP_BINK"));
    let skip_intro_primary = std::env::var_os("XIAOHU_SKIP_INTRO");
    let skip_intro_alias = std::env::var_os("VICTORY_SKIP_INTRO");
    let (mode, intro_setting) = resolve_mode_with(
        skip_bink.as_deref(),
        skip_intro_primary.as_deref(),
        skip_intro_alias.as_deref(),
        ini_value,
        saves_dir,
        saves_dir_has_slot,
    );
    if mode != Mode::Off {
        tracing::info!(?mode, setting = ?intro_setting, "Bink movies are skipped");
    } else {
        tracing::info!(?mode, setting = ?intro_setting, "Bink intro movie will play");
    }
    mode
}

/// Decides the Bink movie-skip mode once at startup using `XIAOHU_SKIP_BINK`,
/// `XIAOHU_SKIP_INTRO` (and `VICTORY_*` aliases), the `settings.ini`
/// `skip_intro` value (if not cleared in `victory-settings.txt`), and the
/// title's `saves` folder in the data directory in use.
pub fn configure_intro(ini_value: Option<&str>, saves_dir: &Path) {
    let _ = RESOLVED_MODE.get_or_init(|| resolve_mode_from_env(ini_value, saves_dir));
}

/// The start of the player's movie structure (`HBINK` points at it).
#[repr(C)]
#[allow(dead_code)] // the layout; not every field is read
struct Movie {
    width: u32,
    height: u32,
    frames: u32,
    /// The frame shown now, from 1.
    frame_num: u32,
    last_frame_num: u32,
    frame_rate: u32,
    frame_rate_div: u32,
    read_error: u32,
    open_flags: u32,
}
const _: () = {
    assert!(std::mem::size_of::<Movie>() == 0x24);
    assert!(std::mem::offset_of!(Movie, width) == 0x00);
    assert!(std::mem::offset_of!(Movie, height) == 0x04);
    assert!(std::mem::offset_of!(Movie, frames) == 0x08);
    assert!(std::mem::offset_of!(Movie, frame_num) == 0x0c);
    assert!(std::mem::offset_of!(Movie, last_frame_num) == 0x10);
    assert!(std::mem::offset_of!(Movie, frame_rate) == 0x14);
    assert!(std::mem::offset_of!(Movie, frame_rate_div) == 0x18);
    assert!(std::mem::offset_of!(Movie, read_error) == 0x1c);
    assert!(std::mem::offset_of!(Movie, open_flags) == 0x20);
};

/// `open_flags`: the movie starts over after its last frame.
const WILL_LOOP: u32 = 0x80;

/// The wrapped exports, in the order of [`WRAPPERS`].
const NAMES: [&str; 9] = [
    "BinkClose",
    "BinkWait",
    "BinkShouldSkip",
    "BinkDoFrame",
    "BinkDoFrameAsync",
    "BinkDoFrameAsyncMulti",
    "BinkDoFrameAsyncWait",
    "BinkNextFrame",
    "BinkGoto",
];
const CLOSE: usize = 0;

type Export = extern "system" fn(*mut Movie, usize, usize, usize) -> usize;

const WRAPPERS: [Export; 9] = [
    close,
    wait,
    should_skip,
    do_frame,
    do_frame_async,
    do_frame_async_multi,
    do_frame_async_wait,
    next_frame,
    goto,
];

/// The DLL's own address of each wrapped export (0 until bound).
static ORIGINALS: [AtomicUsize; 9] = [const { AtomicUsize::new(0) }; 9];
/// The [`Mode`] the wrappers were bound with.
static MODE: AtomicU8 = AtomicU8::new(Mode::Off as u8);
#[derive(Clone, Copy)]
enum Seen {
    Played,
    Skipped,
    SkippedLooping {
        frame: Duration,
        due: Option<Instant>,
    },
}

/// Read-mostly cache; only skipped looping waits update an existing entry.
static MOVIES: RwLock<Option<HashMap<usize, Seen>>> = RwLock::new(None);

/// The address an import of `dll!name` found at `address` is bound to:
/// a wrapper when movies are skipped and it is a wrapped Bink export.
pub fn wrap(dll: &str, name: &str, address: usize) -> usize {
    let mode = *RESOLVED_MODE.get_or_init(|| {
        let saves = crate::runtime::title().saves();
        resolve_mode_from_env(None, &saves)
    });
    wrap_with(mode, dll, name, address)
}

fn wrap_with(mode: Mode, dll: &str, name: &str, address: usize) -> usize {
    let is_bink = dll
        .get(..4)
        .is_some_and(|start| start.eq_ignore_ascii_case("bink"));
    if mode == Mode::Off || !is_bink || address == 0 {
        return address;
    }
    let Some(i) = NAMES.iter().position(|&n| n == name) else {
        return address;
    };
    // One Bink DLL: the wrappers call the first one's exports.
    let first = ORIGINALS[i].compare_exchange(0, address, Ordering::AcqRel, Ordering::Acquire);
    if first.is_err_and(|bound| bound != address) {
        tracing::warn!(dll, name, "a second Bink DLL: its movies are not skipped");
        return address;
    }
    MODE.store(mode as u8, Ordering::Relaxed);
    WRAPPERS[i] as usize
}

/// Calls the DLL's own export `i`.
fn forward(i: usize, movie: *mut Movie, a: usize, b: usize, c: usize) -> usize {
    let address = ORIGINALS[i].load(Ordering::Acquire);
    // SAFETY: only a wrapper calls this, and a wrapper is only bound once
    // its original is stored; every wrapped export has this shape (see the
    // module comment).
    let original: Export = unsafe { std::mem::transmute::<usize, Export>(address) };
    original(movie, a, b, c)
}

fn movies_read() -> std::sync::RwLockReadGuard<'static, Option<HashMap<usize, Seen>>> {
    MOVIES.read().unwrap_or_else(|e| e.into_inner())
}

fn movies_write() -> std::sync::RwLockWriteGuard<'static, Option<HashMap<usize, Seen>>> {
    MOVIES.write().unwrap_or_else(|e| e.into_inner())
}

/// Whether `movie` is skipped, deciding it the first time. A skipped movie
/// has its terminal frame fields initialized once; cached hits are read-only.
fn skipped(movie: *mut Movie) -> bool {
    !matches!(seen(movie), Seen::Played)
}

fn seen(movie: *mut Movie) -> Seen {
    if movie.is_null() {
        return Seen::Played;
    }
    let key = movie as usize;
    if let Some(decision) = movies_read()
        .as_ref()
        .and_then(|movies| movies.get(&key))
        .copied()
    {
        return decision;
    }

    let (decision, width, height, frames, looping) = {
        let mut guard = movies_write();
        let movies = guard.get_or_insert_with(HashMap::new);
        if let Some(&decision) = movies.get(&key) {
            return decision;
        }

        let (width, height, frames, read_error, open_flags) = {
            // SAFETY: the title passes the live handle opened by Bink; the
            // pointer addresses the movie structure, which starts with `Movie`.
            let movie = unsafe { &*movie };
            (
                movie.width,
                movie.height,
                movie.frames,
                movie.read_error,
                movie.open_flags,
            )
        };
        let looping = open_flags & WILL_LOOP != 0;
        let mode = MODE.load(Ordering::Relaxed);
        let wanted = if mode == Mode::Intro as u8 {
            let first = !FIRST_SEEN.swap(true, Ordering::Relaxed);
            first && !looping && read_error == 0 && (width, height, frames) == INTRO
        } else {
            !looping || mode == Mode::All as u8
        };
        let skip = frames > 0 && wanted;
        let decision = if skip {
            // SAFETY: Bink supplied a live handle. The MOVIES write lock
            // serializes this first classification; skipped frame exports
            // return before calling the DLL, and the title reads these fields.
            let movie = unsafe { &mut *movie };
            movie.frame_num = frames;
            movie.last_frame_num = frames;
            if looping {
                Seen::SkippedLooping {
                    frame: frame_time(movie.frame_rate, movie.frame_rate_div),
                    due: None,
                }
            } else {
                Seen::Skipped
            }
        } else {
            Seen::Played
        };
        movies.insert(key, decision);
        (decision, width, height, frames, looping)
    };
    let skip = !matches!(decision, Seen::Played);
    tracing::info!(width, height, frames, looping, skip, "Bink movie");
    decision
}

fn frame_time(rate: u32, div: u32) -> Duration {
    if rate == 0 || div == 0 {
        return Duration::from_secs(1) / 30;
    }
    (Duration::from_secs(u64::from(div)) / rate)
        .clamp(Duration::from_nanos(1), Duration::from_secs(1))
}

fn skipped_wait(movie: *mut Movie, now: impl FnOnce() -> Instant) -> Option<usize> {
    match seen(movie) {
        Seen::Played => None,
        Seen::Skipped => Some(0),
        Seen::SkippedLooping { due, .. } => {
            let now = now();
            if due.is_some_and(|due| now < due) {
                return Some(1);
            }
            // Another waiter may advance the deadline, or close may remove
            // this entry. Recheck under the write lock without touching the
            // movie's fields or classifying the address again.
            let mut movies = movies_write();
            let Some(entry) = movies.as_mut().and_then(|movies| movies.get_mut(&(movie as usize)))
            else {
                return Some(1);
            };
            match entry {
                Seen::Played => None,
                Seen::Skipped => Some(0),
                Seen::SkippedLooping { frame, due } => {
                    if due.is_some_and(|due| now < due) {
                        Some(1)
                    } else {
                        *due = Some(now + *frame);
                        Some(0)
                    }
                }
            }
        }
    }
}

extern "system" fn wait(movie: *mut Movie, a: usize, b: usize, c: usize) -> usize {
    skipped_wait(movie, Instant::now).unwrap_or_else(|| forward(1, movie, a, b, c))
}

extern "system" fn close(movie: *mut Movie, a: usize, b: usize, c: usize) -> usize {
    {
        let mut guard = movies_write();
        if let Some(movies) = guard.as_mut() {
            movies.remove(&(movie as usize));
        }
    }
    forward(CLOSE, movie, a, b, c)
}

/// Generates the wrapper of export `$i` (in [`NAMES`]): it answers
/// `$skipped` for a skipped movie and calls the DLL for any other.
macro_rules! wrapper {
    ($name:ident, $i:literal, $skipped:expr) => {
        extern "system" fn $name(movie: *mut Movie, a: usize, b: usize, c: usize) -> usize {
            if skipped(movie) {
                return $skipped;
            }
            forward($i, movie, a, b, c)
        }
    };
}

// Nothing to skip; decoding done at once
// (a started asynchronous decode is reported started and finished); no
// advancing or seeking off the last frame.
wrapper!(should_skip, 2, 0);
wrapper!(do_frame, 3, 0);
wrapper!(do_frame_async, 4, 1);
wrapper!(do_frame_async_multi, 5, 1);
wrapper!(do_frame_async_wait, 6, 1);
wrapper!(next_frame, 7, 0);
wrapper!(goto, 8, 0);

/// Resolves through `inner`, binding the title's Bink exports to the
/// wrappers above when `XIAOHU_SKIP_BINK` asks for it.
pub struct SkipMovies<'a> {
    pub inner: &'a dyn ImportResolver,
}

impl ImportResolver for SkipMovies<'_> {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        match (self.inner.resolve(dll, symbol), symbol) {
            (
                Resolution::Found {
                    address,
                    provenance: Provenance::Title,
                },
                ImportSymbol::Name { name, .. },
            ) => Resolution::Found {
                address: wrap(dll, name, address),
                provenance: Provenance::Title,
            },
            (found, _) => found,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_values() {
        let mode = |v: &str| parse_mode(Some(OsStr::new(v)));
        assert_eq!(parse_mode(None), Mode::Off);
        assert_eq!(mode(""), Mode::Off);
        assert_eq!(mode("0"), Mode::Off);
        assert_eq!(mode("1"), Mode::NotLooping);
        assert_eq!(mode("all"), Mode::All);
        assert_eq!(mode(" ALL "), Mode::All);
        assert_eq!(mode("yes"), Mode::Off);
    }

    #[test]
    fn loop_pacing_uses_the_movie_rate_and_bounds_extremes() {
        assert_eq!(frame_time(30, 1), Duration::from_secs(1) / 30);
        assert_eq!(frame_time(30_000, 1001), Duration::from_secs(1001) / 30_000);
        assert_eq!(frame_time(0, 1), Duration::from_secs(1) / 30);
        assert_eq!(frame_time(30, 0), Duration::from_secs(1) / 30);
        assert_eq!(frame_time(1, 10), Duration::from_secs(1));
        assert_eq!(frame_time(u32::MAX, 1), Duration::from_nanos(1));
    }

    static CALLS: AtomicUsize = AtomicUsize::new(0);
    static CLOSED: AtomicUsize = AtomicUsize::new(0);

    extern "system" fn dll_wait(_: *mut Movie, _: usize, _: usize, _: usize) -> usize {
        CALLS.fetch_add(1, Ordering::Relaxed);
        7
    }
    extern "system" fn dll_next(movie: *mut Movie, _: usize, _: usize, _: usize) -> usize {
        CALLS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the test's own movie.
        unsafe { (*movie).frame_num += 1 };
        0
    }
    extern "system" fn dll_close(_: *mut Movie, _: usize, _: usize, _: usize) -> usize {
        CLOSED.fetch_add(1, Ordering::Relaxed);
        0
    }

    fn movie(frames: u32, open_flags: u32) -> Box<Movie> {
        Box::new(Movie {
            width: 1920,
            height: 1080,
            frames,
            frame_num: 1,
            last_frame_num: 0,
            frame_rate: 30,
            frame_rate_div: 1,
            read_error: 0,
            open_flags,
        })
    }

    fn movies_empty() -> bool {
        MOVIES
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_none_or(HashMap::is_empty)
    }

    // The wrappers' state is global, so all of it in one test.
    #[test]
    fn skips_movies_and_passes_the_rest_through() {
        let bind = |mode, dll: &str, name: &str, f: Export| -> Export {
            let address = wrap_with(mode, dll, name, f as usize);
            // SAFETY: either `f` or a wrapper of the same type.
            unsafe { std::mem::transmute::<usize, Export>(address) }
        };
        let dll = "Bink2Scarlett.dll";
        // Off, other DLLs and exports that are not wrapped stay as they are.
        assert_eq!(wrap_with(Mode::Off, dll, "BinkWait", 0x1000), 0x1000);
        assert_eq!(wrap_with(Mode::All, "game.dll", "BinkWait", 0x1000), 0x1000);
        assert_eq!(wrap_with(Mode::All, dll, "BinkGetRects", 0x1000), 0x1000);

        let wait = bind(Mode::NotLooping, dll, "BinkWait", dll_wait);
        let next = bind(Mode::NotLooping, dll, "BinkNextFrame", dll_next);
        let close = bind(Mode::NotLooping, dll, "BinkClose", dll_close);
        let do_async = bind(Mode::NotLooping, dll, "BinkDoFrameAsyncMulti", dll_wait);
        assert_ne!(wait as usize, dll_wait as *const () as usize);
        // A second Bink DLL keeps its own exports.
        assert_eq!(
            wrap_with(Mode::NotLooping, "bink2other.dll", "BinkWait", 0x2000),
            0x2000
        );

        // A movie that plays once is on its last frame at its first wait,
        // and stays there; the DLL is not called until it is closed.
        let mut intro = movie(300, 0);
        let intro_ptr: *mut Movie = &mut *intro;
        assert_eq!(wait(intro_ptr, 0, 0, 0), 0);
        assert_eq!((intro.frame_num, intro.last_frame_num), (300, 300));

        // Cached async callbacks on one movie are read-only and can share the
        // map read lock instead of serializing on a process-wide mutex.
        let intro_addr = intro_ptr as usize;
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(move || {
                    for _ in 0..128 {
                        assert_eq!(do_async(intro_addr as *mut Movie, 0, 0, 0), 1);
                    }
                });
            }
        });

        // Concurrent first callbacks still publish one decision and initialize
        // the terminal frame fields exactly once under the map write lock.
        let mut parallel = movie(300, 0);
        let parallel_ptr: *mut Movie = &mut *parallel;
        let parallel_addr = parallel_ptr as usize;
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(move || {
                    for _ in 0..128 {
                        assert_eq!(do_async(parallel_addr as *mut Movie, 0, 0, 0), 1);
                    }
                });
            }
        });
        assert_eq!((parallel.frame_num, parallel.last_frame_num), (300, 300));
        assert_eq!(do_async(intro_ptr, 0, 0, 0), 1);
        assert_eq!(next(intro_ptr, 0, 0, 0), 0);
        assert_eq!(intro.frame_num, 300);
        assert_eq!(CALLS.load(Ordering::Relaxed), 0);

        // A looping one plays.
        let mut menu = movie(120, WILL_LOOP);
        let menu_ptr: *mut Movie = &mut *menu;
        assert_eq!(wait(menu_ptr, 0, 0, 0), 7);
        next(menu_ptr, 0, 0, 0);
        assert_eq!(menu.frame_num, 2);
        assert_eq!(CALLS.load(Ordering::Relaxed), 2);

        close(intro_ptr, 0, 0, 0);
        close(menu_ptr, 0, 0, 0);
        close(parallel_ptr, 0, 0, 0);
        assert_eq!(CLOSED.load(Ordering::Relaxed), 3);
        assert!(movies_empty());

        // With `all`, looping movies are skipped too (decided per movie,
        // when it is first seen) and paced at their frame rate so the title
        // does not spin on a movie parked at its last frame.
        bind(Mode::All, dll, "BinkWait", dll_wait);
        let mut menu = movie(120, WILL_LOOP);
        let menu_ptr: *mut Movie = &mut *menu;
        let start = Instant::now();
        let frame = frame_time(30, 1);
        assert_eq!(skipped_wait(menu_ptr, || start), Some(0));
        assert_eq!(skipped_wait(menu_ptr, || start), Some(1));
        assert_eq!(skipped_wait(menu_ptr, || start + frame / 2), Some(1));
        // Another waiter can publish the deadline between the cached read
        // and the write lock; the outer waiter must recheck it.
        assert_eq!(
            skipped_wait(menu_ptr, || {
                assert_eq!(skipped_wait(menu_ptr, || start + frame), Some(0));
                start + frame
            }),
            Some(1)
        );
        assert_eq!(skipped_wait(menu_ptr, || start + frame * 10), Some(0));
        assert_eq!(skipped_wait(menu_ptr, || start + frame * 10), Some(1));
        assert_eq!(menu.frame_num, 120);
        assert_eq!(CALLS.load(Ordering::Relaxed), 2);
        close(menu_ptr, 0, 0, 0);
        assert!(movies_empty());
        // Reopening, even at the same address, has no old deadline.
        assert_eq!(skipped_wait(menu_ptr, || start), Some(0));
        // The export the title calls waits for the deadline too, and does not
        // ask the DLL.
        let hour = Duration::from_secs(3600);
        assert_eq!(skipped_wait(menu_ptr, || start + hour), Some(0));
        assert_eq!(wait(menu_ptr, 0, 0, 0), 1);
        assert_eq!(CALLS.load(Ordering::Relaxed), 2);
        close(menu_ptr, 0, 0, 0);
        // A null handle (a failed open) goes to the DLL.
        assert_eq!(wait(std::ptr::null_mut(), 0, 0, 0), 7);

        // The intro only: the first movie, when it is the 4K one of 450
        // frames; not another movie, nor a later one like the intro.
        bind(Mode::Intro, dll, "BinkWait", dll_wait);
        let intro = || {
            let mut m = movie(450, 0);
            (m.width, m.height) = (3840, 2160);
            m
        };
        let mut first = intro();
        let first_ptr: *mut Movie = &mut *first;
        let mut again = intro();
        let again_ptr: *mut Movie = &mut *again;
        let mut logo = movie(450, 0);
        let logo_ptr: *mut Movie = &mut *logo;
        assert_eq!(wait(first_ptr, 0, 0, 0), 0);
        assert_eq!(first.frame_num, 450);
        assert_eq!(wait(again_ptr, 0, 0, 0), 7);
        assert_eq!(wait(logo_ptr, 0, 0, 0), 7);
        for m in [first_ptr, again_ptr, logo_ptr] {
            close(m, 0, 0, 0);
        }
        // A first movie that is not the intro: nothing is skipped.
        FIRST_SEEN.store(false, Ordering::Relaxed);
        let mut logo = movie(450, 0);
        let logo_ptr: *mut Movie = &mut *logo;
        let mut late = intro();
        let late_ptr: *mut Movie = &mut *late;
        assert_eq!(wait(logo_ptr, 0, 0, 0), 7);
        assert_eq!(wait(late_ptr, 0, 0, 0), 7);
        close(logo_ptr, 0, 0, 0);
        close(late_ptr, 0, 0, 0);

        // A looping 4K 450-frame movie (e.g. a looping menu background) must play,
        // and no later movie is skipped.
        FIRST_SEEN.store(false, Ordering::Relaxed);
        let mut looping_4k = intro();
        looping_4k.open_flags = WILL_LOOP;
        let looping_ptr: *mut Movie = &mut *looping_4k;
        let mut later_intro = intro();
        let later_ptr: *mut Movie = &mut *later_intro;
        assert_eq!(wait(looping_ptr, 0, 0, 0), 7);
        assert_eq!(wait(later_ptr, 0, 0, 0), 7);
        close(looping_ptr, 0, 0, 0);
        close(later_ptr, 0, 0, 0);

        // An odd first movie with a read error or zero frames falls back to playing.
        FIRST_SEEN.store(false, Ordering::Relaxed);
        let mut bad_read = intro();
        bad_read.read_error = 1;
        let bad_read_ptr: *mut Movie = &mut *bad_read;
        assert_eq!(wait(bad_read_ptr, 0, 0, 0), 7);
        close(bad_read_ptr, 0, 0, 0);

        FIRST_SEEN.store(false, Ordering::Relaxed);
        let mut zero_frames = intro();
        zero_frames.frames = 0;
        let zero_ptr: *mut Movie = &mut *zero_frames;
        assert_eq!(wait(zero_ptr, 0, 0, 0), 7);
        close(zero_ptr, 0, 0, 0);

        // A null handle (missing movie / failed open) passes through without
        // consuming FIRST_SEEN; a real intro right after still skips, and
        // subsequent story / in-game TV movies (1920x1080) still play.
        FIRST_SEEN.store(false, Ordering::Relaxed);
        assert_eq!(wait(std::ptr::null_mut(), 0, 0, 0), 7);
        let mut real_intro = intro();
        let real_intro_ptr: *mut Movie = &mut *real_intro;
        let mut story = movie(2132, 0);
        let story_ptr: *mut Movie = &mut *story;
        let mut tv = movie(1350, 0);
        let tv_ptr: *mut Movie = &mut *tv;
        assert_eq!(wait(real_intro_ptr, 0, 0, 0), 0);
        assert_eq!(real_intro.frame_num, 450);
        assert_eq!(wait(story_ptr, 0, 0, 0), 7);
        assert_eq!(wait(tv_ptr, 0, 0, 0), 7);
        for m in [real_intro_ptr, story_ptr, tv_ptr] {
            close(m, 0, 0, 0);
        }
        assert!(movies_empty());
    }

    #[test]
    fn intro_setting_values_and_aliases() {
        for raw in ["auto", "AUTO", " auto ", "\"auto\"", "default", "DEFAULT"] {
            assert_eq!(parse_intro_setting(raw), Some(IntroSetting::Auto), "{raw:?}");
        }
        for raw in ["on", "ON", "1", " 1 ", "\"1\"", "true", "yes", " YES "] {
            assert_eq!(parse_intro_setting(raw), Some(IntroSetting::On), "{raw:?}");
        }
        for raw in ["off", "OFF", "0", " 0 ", "\"0\"", "false", "no", " No "] {
            assert_eq!(parse_intro_setting(raw), Some(IntroSetting::Off), "{raw:?}");
        }
        for raw in ["", "  ", "\"\"", "maybe", "2", "all"] {
            assert_eq!(parse_intro_setting(raw), None, "{raw:?}");
        }

        let resolve = |p: Option<&str>, a: Option<&str>, ini: Option<&str>| {
            resolve_intro_setting_in(
                "XIAOHU_SKIP_INTRO",
                p.map(OsStr::new),
                "VICTORY_SKIP_INTRO",
                a.map(OsStr::new),
                ini,
            )
        };
        assert_eq!(resolve(None, None, None), IntroSetting::Auto);
        assert_eq!(resolve(Some("1"), Some("0"), Some("off")), IntroSetting::On);
        assert_eq!(resolve(Some("0"), Some("1"), Some("on")), IntroSetting::Off);
        assert_eq!(resolve(Some("auto"), Some("1"), Some("on")), IntroSetting::Auto);
        assert_eq!(resolve(Some(""), Some("1"), Some("off")), IntroSetting::On);
        assert_eq!(resolve(None, Some("0"), Some("on")), IntroSetting::Off);
        assert_eq!(resolve(None, None, Some("on")), IntroSetting::On);
        assert_eq!(resolve(None, None, Some("off")), IntroSetting::Off);
        assert_eq!(resolve(None, None, Some("auto")), IntroSetting::Auto);
        assert_eq!(resolve(Some("bogus"), Some("1"), Some("on")), IntroSetting::Auto);
    }

    #[test]
    fn intro_decision_no_save_save_on_off_and_unreadable_folder() {
        use std::sync::atomic::AtomicUsize;

        static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);
        let base = std::env::temp_dir().join(format!(
            "xiaohu-bink-intro-test-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("create temp test root");

        // 1. Auto + missing saves folder -> play (false).
        let missing = base.join("missing-saves");
        assert!(!should_skip_intro_with(
            IntroSetting::Auto,
            &missing,
            saves_dir_has_slot
        ));

        // 2. Auto + empty saves folder (and empty subdirectories only) -> play (false).
        let empty_dir = base.join("empty-saves");
        std::fs::create_dir_all(empty_dir.join("0009000000000001").join("scid")).unwrap();
        assert!(!should_skip_intro_with(
            IntroSetting::Auto,
            &empty_dir,
            saves_dir_has_slot
        ));

        // 3. Auto + files that are no saved game (a loose file, the title's
        // profile container, an empty slot) -> play (false).
        let nested_save = base.join("nested-save");
        let scid = nested_save.join("0009000000000001").join("00000000-0000-0000-0000-000000000000");
        std::fs::create_dir_all(scid.join("Player~deadbeef").join("v1")).unwrap();
        std::fs::create_dir_all(scid.join("SARC0000~cafe").join("v1")).unwrap();
        std::fs::write(nested_save.join("save.zip"), b"x").unwrap();
        std::fs::write(scid.join("Player~deadbeef").join("v1").join("manifest"), b"m").unwrap();
        assert!(!should_skip_intro_with(
            IntroSetting::Auto,
            &nested_save,
            saves_dir_has_slot
        ));

        // 4. Auto + a saved game in a slot -> skip (true).
        std::fs::write(scid.join("SARC0000~cafe").join("v1").join("0"), b"s").unwrap();
        assert!(should_skip_intro_with(
            IntroSetting::Auto,
            &nested_save,
            saves_dir_has_slot
        ));

        // 5. On -> always skip (even with no save or unreadable folder).
        assert!(should_skip_intro_with(
            IntroSetting::On,
            &missing,
            |_| Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied"))
        ));

        // 6. Off -> never skip (even when a save exists).
        assert!(!should_skip_intro_with(
            IntroSetting::Off,
            &nested_save,
            saves_dir_has_slot
        ));

        // 7. Auto + unreadable folder -> play (false), both via read_dir error
        // on a non-directory path and via injected PermissionDenied.
        let not_a_dir = base.join("not-a-dir");
        std::fs::write(&not_a_dir, b"file").unwrap();
        assert!(saves_dir_has_slot(&not_a_dir).is_err());
        assert!(!should_skip_intro_with(
            IntroSetting::Auto,
            &not_a_dir,
            saves_dir_has_slot
        ));
        assert!(!should_skip_intro_with(
            IntroSetting::Auto,
            &nested_save,
            |_| Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "access denied"))
        ));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_mode_precedence() {
        let p = Path::new("saves");
        // XIAOHU_SKIP_BINK wins when active.
        assert_eq!(
            resolve_mode_with(Some(OsStr::new("1")), Some(OsStr::new("0")), None, Some("off"), p, |_| Ok(false)).0,
            Mode::NotLooping
        );
        assert_eq!(
            resolve_mode_with(Some(OsStr::new("all")), Some(OsStr::new("0")), None, None, p, |_| Ok(false)).0,
            Mode::All
        );
        // XIAOHU_SKIP_BINK=0 still allows XIAOHU_SKIP_INTRO.
        assert_eq!(
            resolve_mode_with(Some(OsStr::new("0")), Some(OsStr::new("1")), None, None, p, |_| Ok(false)).0,
            Mode::Intro
        );
        // Auto default skips iff a save exists.
        assert_eq!(
            resolve_mode_with(None, None, None, None, p, |_| Ok(false)),
            (Mode::Off, IntroSetting::Auto)
        );
        assert_eq!(
            resolve_mode_with(None, None, None, None, p, |_| Ok(true)),
            (Mode::Intro, IntroSetting::Auto)
        );
        // Legacy alias VICTORY_SKIP_INTRO=1 / 0 still works.
        assert_eq!(
            resolve_mode_with(None, None, Some(OsStr::new("1")), None, p, |_| Ok(false)),
            (Mode::Intro, IntroSetting::On)
        );
        assert_eq!(
            resolve_mode_with(None, None, Some(OsStr::new("0")), Some("on"), p, |_| Ok(true)),
            (Mode::Off, IntroSetting::Off)
        );
    }
}
