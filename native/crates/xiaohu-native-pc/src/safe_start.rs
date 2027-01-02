//! A start without what most often ends the game, once it has ended badly twice in a row (`docs/PC_SYSTEM.md`, "A safe start").
//!
//! `XIAOHU_NATIVE_SAFE_START=1` (off by itself: nothing is written and nobody is asked). A note beside the player's settings says that the game runs; a good
//! end takes it away. Where it is still there, the last run was cut short: a crash, a lost card, a PC that went down, or somebody who ended the process
//! by force. After two such ends in a row, with the same version, the player is asked before the game begins. With "Yes" this one start goes without
//! [`WITHOUT`] and Neural Rendering. None of that is written into the player's files, so the start after it is as before, and so is one from the menu.
//!
//! It never goes round in circles. After "No", and after a safe start that ended badly too (then none of this was the cause), the count begins anew. After a
//! safe start that ended well, one more bad end is enough for the question.
//!
//! `XIAOHU_NATIVE_SAFE_START=now`: this start is a safe one, and nobody is asked.
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock, PoisonError};

use xiaohu_native_core::i18n;

const SWITCH: &str = "XIAOHU_NATIVE_SAFE_START";
/// The note, beside the player's settings.
const NOTE: &str = "last-start.txt";
/// So many bad ends in a row, and the player is asked.
const ENOUGH: u32 = 2;
const VERSION: &str = include_str!("../../../../VERSION");

/// What a safe start says, whatever the player, the launcher or its lines have said: rays and what lives by them, generated pictures, mods, the compute
/// beside the draws, more detail far away, "60 fps", the betas that are on by themselves (`panels/f1/base/begin.rs`, `BY_THEMSELVES`), and the switches for
/// memory that are off by themselves. (What else is on by itself mends something, and stays.)
const WITHOUT: &[(&str, &str)] = &[
    ("XIAOHU_NATIVE_RAY_TRACING", "off"),
    ("XIAOHU_NATIVE_RR", "0"),
    ("XIAOHU_NATIVE_WATER_FILTER", "0"),
    ("XIAOHU_NATIVE_FINE_HAIR", "0"),
    ("XIAOHU_NATIVE_FRAME_GENERATION", "off"),
    ("XIAOHU_NATIVE_NO_MODS", "1"),
    ("XIAOHU_NATIVE_SECOND_QUEUE", "0"),
    ("XIAOHU_NATIVE_PC_RENDER_RELATIVES", "0"),
    ("XIAOHU_NATIVE_KEPT_TIGHT", "0"),
    ("XIAOHU_NATIVE_FETCH_BACK", "0"),
    ("XIAOHU_NATIVE_EIGHT_GB_MODE", "0"),
    ("XIAOHU_NATIVE_FAR_DETAIL", "0"),
    ("XIAOHU_NATIVE_FPS60", "0"),
    ("XIAOHU_NATIVE_EXTRA_FPS", "0"),
    ("XIAOHU_NATIVE_FASTER_RAYS", "0"),
    ("XIAOHU_NATIVE_LEANER_OBJECTS", "0"),
    ("XIAOHU_NATIVE_PC_SOFT_MEMORY", "0"),
    ("XIAOHU_NATIVE_PC_RENDER_AHEAD_COMPLETE", "0"),
    ("XIAOHU_NATIVE_PC_LIGHT_HALVES", "0"),
    ("XIAOHU_NATIVE_RAYLESS_LIGHT", "0"),
    ("XIAOHU_NATIVE_PC_FILES_HEAP_MEND", "0"),
    (crate::render::reflex::TIMING, "0"),
    ("XIAOHU_NATIVE_RAYLESS_LEAN", "0"),
    ("XIAOHU_NATIVE_ESTIMATE_QUICK", "0"),
    (crate::engine::parts::SAVINGS_SWITCH, "0"),
    (crate::engine::crisp_shadows::SWITCH, "0"),
    ("XIAOHU_NATIVE_LAMPS_BY_SETTING", "0"),
    ("XIAOHU_NATIVE_LAMP_STRUCTURES", "0"),
    (xiaohu_native_core::processors::INTEL_TRY_SWITCH, "0"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wanted {
    No,
    Asks,
    Now,
}

fn wanted(said: Option<&str>) -> Wanted {
    match said.map(|text| text.trim().to_ascii_lowercase()).as_deref() {
        Some("now") => Wanted::Now,
        Some("1" | "on" | "true" | "yes") => Wanted::Asks,
        _ => Wanted::No,
    }
}

/// What the file says.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Note {
    version: String,
    /// Bad ends in a row before this run.
    bad: u32,
    /// This run is a safe one.
    safe: bool,
    /// The run has begun, and no good end has been seen.
    open: bool,
}

impl Note {
    fn read(text: &str) -> Option<Note> {
        let of = |key: &str| text.lines().find_map(|line| line.split_once('=').filter(|(k, _)| k.trim() == key).map(|(_, v)| v.trim()));
        Some(Note { version: of("version")?.to_owned(), bad: of("bad")?.parse().ok()?, safe: of("safe")? == "1", open: of("open")? == "1" })
    }

    fn text(&self) -> String {
        format!("version={}\nbad={}\nsafe={}\nopen={}\n", self.version, self.bad, u8::from(self.safe), u8::from(self.open))
    }

    /// What stays of it when the run is over without a bad end; nothing: the file goes. `began`: the game began at all.
    fn closed(&self, began: bool) -> Option<Note> {
        let bad = match (self.safe, began) {
            // (What it went without may well be the cause: the next bad end is enough.)
            (true, _) => ENOUGH - 1,
            (false, true) => 0,
            (false, false) => self.bad,
        };
        (bad != 0).then(|| Note { bad, safe: false, open: false, ..self.clone() })
    }
}

/// What the start is to be, by the note of the one before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Next {
    /// As ever, behind so many bad ends.
    AsEver(u32),
    Ask(u32),
    /// The safe start ended badly too.
    NoHelp,
}

fn next(before: Option<&Note>, version: &str) -> Next {
    // (Another version may have mended it.)
    let Some(before) = before.filter(|note| note.version == version) else { return Next::AsEver(0) };
    let ends = before.bad.saturating_add(1);
    match (before.open, before.safe) {
        (false, _) => Next::AsEver(before.bad),
        (true, true) => Next::NoHelp,
        (true, false) if ends >= ENOUGH => Next::Ask(ends),
        (true, false) => Next::AsEver(ends),
    }
}

struct Run {
    file: PathBuf,
    note: Note,
}

static RUN: OnceLock<Run> = OnceLock::new();
/// The variables of a safe start as they were before it.
static BEFORE: Mutex<Vec<(&str, Option<OsString>)>> = Mutex::new(Vec::new());

/// All of it is on the disk when this comes back: the PC may go down with the game.
fn write(file: &Path, note: Option<&Note>) -> std::io::Result<()> {
    let Some(note) = note else {
        return std::fs::remove_file(file).or_else(|why| if why.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(why) });
    };
    let mut to = std::fs::File::create(file)?;
    to.write_all(note.text().as_bytes())?;
    to.sync_all()
}

/// Before anything reads the player's settings, and once this process alone has the folder `data`. `speaks`: has our texts in the player's language.
pub(crate) fn begins(data: &Path, speaks: impl FnOnce()) {
    let wanted = wanted(std::env::var(SWITCH).ok().as_deref());
    if wanted == Wanted::No {
        return;
    }
    let file = data.join(NOTE);
    let before = std::fs::read_to_string(&file).ok().and_then(|text| Note::read(&text));
    let (mut bad, mut safe) = (0, wanted == Wanted::Now);
    if !safe {
        match next(before.as_ref(), VERSION.trim()) {
            Next::AsEver(ends) => {
                bad = ends;
                if ends > 0 {
                    tracing::info!("safe start: bad ends in a row: {ends} (at {ENOUGH} the player is asked)");
                }
            }
            Next::Ask(ends) => {
                speaks();
                safe = crate::mods::says_yes(i18n::text("start.safe.ask"), true);
                tracing::info!("safe start: the last {ends} runs did not end well; asked whether to go once without the usual causes, the player says {}", if safe { "yes" } else { "no" });
            }
            Next::NoHelp => {
                tracing::warn!("safe start: the last run was a safe one and did not end well either: what it went without is not the cause, and this start is as ever");
            }
        }
    }
    if safe {
        goes_without();
    }
    let note = Note { version: VERSION.trim().to_owned(), bad, safe, open: true };
    if let Err(why) = write(&file, Some(&note)) {
        // (An old note may be there still, and would be counted again and again.)
        let _ = std::fs::remove_file(&file);
        tracing::warn!("safe start: {} is not written, so the next start does not know how this one ends: {why}", file.display());
    }
    let _ = RUN.set(Run { file, note });
}

fn goes_without() {
    let mut before = BEFORE.lock().unwrap_or_else(PoisonError::into_inner);
    for &(name, value) in WITHOUT {
        before.push((name, std::env::var_os(name)));
        // SAFETY: Windows has a lock of its own for these.
        unsafe { std::env::set_var(name, value) };
    }
    // (A start from the menu is as before, not one more like this.)
    before.push((SWITCH, Some("1".into())));
    let all: Vec<String> = WITHOUT.iter().map(|(name, value)| format!("{name}={value}")).collect();
    tracing::warn!("safe start: this start alone goes without Neural Rendering and with {}; nothing of it is written into the player's files", all.join(" "));
}

/// Whether this start is a safe one.
pub(crate) fn is_safe() -> bool {
    RUN.get().is_some_and(|run| run.note.safe)
}

/// The settings are read. (Neural Rendering has no variable. The player's choice stays as it is, in the menu too: a profile saved in this run would have it
/// off for good otherwise.)
pub(crate) fn settings_are_read() {
    if is_safe() {
        crate::render::neural::ask(false);
    }
}

/// What the player reads once the game is there: over which head, and the words.
pub(crate) fn notice() -> Option<(String, String)> {
    is_safe().then(|| (i18n::text("start.safe.head").to_owned(), i18n::text("start.safe.notice").to_owned()))
}

/// The game is started again from within: what the safe start has changed is as it was.
pub(crate) fn gives_back(new: &mut Command) {
    for (name, was) in BEFORE.lock().unwrap_or_else(PoisonError::into_inner).iter() {
        match was {
            Some(was) => new.env(name, was),
            None => new.env_remove(name),
        };
    }
}

fn closes(began: bool) {
    if let Some(run) = RUN.get()
        && let Err(why) = write(&run.file, run.note.closed(began).as_ref())
    {
        tracing::warn!("safe start: {} still says that the game runs: {why}", run.file.display());
    }
}

/// The process ends with this code.
pub(crate) fn ended(code: u32) {
    const BY_THE_CONSOLE: u32 = 0xC000_013A;
    if [0, BY_THE_CONSOLE].contains(&code) {
        closes(true);
    }
}

/// The game could not begin, and has said why: that is no bad end.
pub(crate) fn never_began() {
    closes(false);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(bad: u32, safe: bool, open: bool) -> Note {
        Note { version: "4.1.3".into(), bad, safe, open }
    }

    #[test]
    fn off_by_itself() {
        for said in [None, Some(""), Some("0"), Some("off"), Some("2")] {
            assert_eq!(wanted(said), Wanted::No, "{said:?}");
        }
        assert_eq!([wanted(Some("1")), wanted(Some(" ON ")), wanted(Some("now "))], [Wanted::Asks, Wanted::Asks, Wanted::Now]);
    }

    #[test]
    fn a_note_is_read_as_it_was_written() {
        for is in [note(0, false, true), note(1, true, true), note(1, false, false)] {
            assert_eq!(Note::read(&is.text()), Some(is));
        }
        // (Cut short, as by a PC that went down.)
        for text in ["", "version=4.1.3\nbad=1\n", "version=4.1.3\nbad=x\nsafe=0\nopen=1\n", "\0\0\0"] {
            assert_eq!(Note::read(text), None, "{text:?}");
        }
    }

    #[test]
    fn the_second_bad_end_in_a_row_asks() {
        let of = |note: Note| next(Some(&note), "4.1.3");
        assert_eq!(next(None, "4.1.3"), Next::AsEver(0));
        assert_eq!(of(note(0, false, true)), Next::AsEver(1));
        assert_eq!(of(note(1, false, true)), Next::Ask(2));
        // (With another version it begins anew.)
        assert_eq!(next(Some(&note(1, false, true)), "4.1.4"), Next::AsEver(0));
    }

    #[test]
    fn it_does_not_go_round_in_circles() {
        // A safe start that ends badly too: as ever, from nought.
        assert_eq!(next(Some(&note(0, true, true)), "4.1.3"), Next::NoHelp);
        // One that ends well: the next one is as ever, and one bad end behind it asks.
        let after = note(0, true, true).closed(true).unwrap();
        assert_eq!(next(Some(&after), "4.1.3"), Next::AsEver(1));
        assert_eq!(next(Some(&note(1, false, true)), "4.1.3"), Next::Ask(2));
    }

    #[test]
    fn a_good_end_leaves_nothing_and_one_that_never_began_counts_for_nothing() {
        assert_eq!(note(1, false, true).closed(true), None);
        assert_eq!(note(1, false, true).closed(false), Some(note(1, false, false)));
        assert_eq!(note(0, false, true).closed(false), None);
    }

    #[test]
    fn the_file_comes_and_goes() {
        let file = std::env::temp_dir().join(format!("xiaohu-native-safe-start-{}.txt", std::process::id()));
        write(&file, Some(&note(1, false, true))).unwrap();
        assert_eq!(Note::read(&std::fs::read_to_string(&file).unwrap()), Some(note(1, false, true)));
        write(&file, None).unwrap();
        assert!(!file.exists());
        // (Nothing there is as good.)
        write(&file, None).unwrap();
    }

    #[test]
    fn what_it_names_is_there() {
        for key in ["neural_rendering", "ray_tracing", "frame_generation"] {
            assert!(crate::settings::named(key, "off").is_ok_and(|pick| pick.is_some()), "{key}");
        }
        for name in ["XIAOHU_NATIVE_RAY_TRACING", "XIAOHU_NATIVE_RR", "XIAOHU_NATIVE_FRAME_GENERATION"] {
            assert!(WITHOUT.iter().any(|(is, _)| *is == name), "{name}");
            assert!(xiaohu_native_game::settings::SETTINGS.iter().any(|def| def.env == Some(name)), "{name}");
        }
        // (A row of the menu, which sets several more: the variable goes before it, `panels/f1/base/begin.rs`.)
        assert!(WITHOUT.contains(&("XIAOHU_NATIVE_FPS60", "0")));
        assert!(WITHOUT.contains(&("XIAOHU_NATIVE_WATER_FILTER", "0")));
        assert!(WITHOUT.contains(&("XIAOHU_NATIVE_FINE_HAIR", "0")));
        for name in [
            crate::engine::crisp_shadows::SWITCH,
            "XIAOHU_NATIVE_LAMPS_BY_SETTING",
            "XIAOHU_NATIVE_LAMP_STRUCTURES",
            xiaohu_native_core::processors::INTEL_TRY_SWITCH,
        ] {
            assert!(WITHOUT.contains(&(name, "0")), "{name}");
        }
        // What is on without a word of the player's is left out, too.
        // (But "Simpler far things": without it the card has more to do and to keep, which is no help here.)
        for row in crate::panels::ON_BY_THEMSELVES.into_iter().filter(|row| *row != "optimised") {
            assert!(WITHOUT.contains(&(crate::panels::variable_of(row).unwrap(), "0")), "{row}");
        }
        for key in ["start.safe.ask", "start.safe.head", "start.safe.notice"] {
            assert!(i18n::lookup(key).is_some(), "{key}");
        }
    }
}
