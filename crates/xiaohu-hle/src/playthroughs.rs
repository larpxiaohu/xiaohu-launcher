//! Playthroughs: groups of the player's saves, each with its own manual slots and
//! its own autosave slot, so that a new game never writes over an old one
//! (`XIAOHU_PLAYTHROUGHS`).
//!
//! ```text
//! <data>/<title>/saves                        the first playthrough: where the saves always were
//! <data>/<title>/playthroughs/chosen.txt      which one the next start plays
//! <data>/<title>/playthroughs/first.txt       the name of the first one, if the player gave it one
//! <data>/<title>/playthroughs/<id>/name.txt   the name of another one
//! <data>/<title>/playthroughs/<id>/<title>/   its saves, save-backups, import-pending, playtime.txt
//! ```
//!
//! No save is ever moved, copied or renamed by a change of the playthrough: one small
//! file is replaced in one step, and the next start reads it. A crash leaves the old
//! choice or the new one. Another playthrough's folder is a data folder of its own for
//! everything that handles saves (import, export, the backup before a start); the title's
//! settings container, `storage` and `settings.ini` stay common to all. Without the
//! feature used there is no such folder, and nothing is read or written elsewhere than
//! before; a version that does not know it plays the first playthrough.
//!
//! What cannot be read is never guessed: with the feature on, a start whose choice cannot be
//! read, or whose folder is not there, plays nothing and says so ([`Chosen::trouble`]). The
//! first playthrough in its place would put a new game's autosave over an old one. A name
//! decides nothing. Nothing here deletes a playthrough.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::SystemTime;

use crate::settings::save_share;
use xiaohu_core::host_files::{START_WAITS_MS, read_held};

/// Whether the feature is on without a word from the player. The launcher asks the
/// program (`victory.exe playthrough list`), so this is the only place that says it.
const ON_BY_DEFAULT: bool = false;

/// In the title's folder: every playthrough but the first.
pub const FOLDER: &str = "playthroughs";
/// The id of the playthrough in the title's own `saves`.
pub const FIRST: &str = "first";
const CHOSEN: &str = "chosen.txt";
const FIRST_NAME: &str = "first.txt";
const NAME: &str = "name.txt";
const HEAD_CHOSEN: &str = "xiaohu playthrough chosen 1";
const HEAD_NAME: &str = "xiaohu playthrough name 1";
/// The last line: a file that was cut off lacks it.
const END: &str = "end";
/// A playthrough being made; without a save in it.
const STAGED: &str = ".new-";
/// Letters in a name, at most.
const NAME_LETTERS: usize = 40;

pub fn enabled() -> bool {
    xiaohu_core::switch::asked_either("XIAOHU_PLAYTHROUGHS", "VICTORY_PLAYTHROUGHS").unwrap_or(ON_BY_DEFAULT)
}

/// The title's containers that belong to no playthrough: its settings.
pub fn is_common(container: &str) -> bool {
    save_share::is_settings(container)
}

/// The playthrough a start plays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chosen {
    /// [`FIRST`], or the name of its folder.
    pub id: String,
    pub name: String,
    /// The data folder its saves are under (`<data_dir>/<title>/saves`): the
    /// title's own for the first one.
    pub data_dir: PathBuf,
    /// Why this is the first one although another was chosen, or may have been. With the
    /// feature on nothing is to be started or imported then.
    pub trouble: Option<String>,
}

impl Chosen {
    pub fn is_first(&self) -> bool {
        self.id == FIRST
    }
}

/// One line of the player's list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub id: String,
    /// `None`: its name file is missing or damaged. It can be played again once the
    /// player has given it a name.
    pub name: Option<String>,
    pub saves: usize,
    /// When a save of it was last written: the title writes one soon after each start.
    pub last_played: Option<SystemTime>,
}

fn is_id(text: &str) -> bool {
    let Some(rest) = text.strip_prefix('p') else { return false };
    let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    let mut parts = rest.split('-');
    let whole = parts.next().is_some_and(|d| digits(d, 8)) && parts.next().is_some_and(|t| digits(t, 6));
    whole
        && parts.next().is_none_or(|n| !n.is_empty() && n.len() < 4 && digits(n, n.len()))
        && parts.next().is_none()
}

/// `<data>/<title>/playthroughs/<id>`: the data folder of a playthrough other than the first.
fn folder_of(title_dir: &Path, id: &str) -> PathBuf {
    title_dir.join(FOLDER).join(id)
}

fn damaged(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

/// The value of one of our small files: a first line that says what it is, `<key>=<value>`
/// and [`END`].
fn read_mark(path: &Path, head: &str, key: &str) -> io::Result<String> {
    let bytes = read_held(path, START_WAITS_MS)?;
    let text = String::from_utf8(bytes).map_err(|_| damaged("it is damaged"))?;
    let mut lines = text.strip_prefix('\u{feff}').unwrap_or(&text).lines();
    let (first, value, end) = (lines.next(), lines.next(), lines.next());
    let value = value.and_then(|line| line.strip_prefix(key)?.strip_prefix('='));
    match value {
        Some(value) if first == Some(head) && end == Some(END) && lines.all(|line| line.trim().is_empty()) => {
            Ok(value.to_owned())
        }
        _ => Err(damaged("it is damaged")),
    }
}

/// Replaces the file in one step, once the new one is on the drive.
fn write_mark(path: &Path, head: &str, key: &str, value: &str) -> io::Result<()> {
    let text = format!("{head}\r\n{key}={value}\r\n{END}\r\n");
    crate::settings::save_ini_with(path, &text, |temp, to| std::fs::rename(temp, to))
}

/// A name as it is kept: one line, without the marks that turn the direction of the
/// text around it.
fn clean_name(name: &str) -> Result<String, String> {
    let shown: String = name
        .chars()
        .map(|c| if c.is_control() || c.is_whitespace() { ' ' } else { c })
        .filter(|c| !matches!(*c, '\u{feff}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .collect();
    let name = shown.split(' ').filter(|word| !word.is_empty()).collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        return Err("A playthrough needs a name.".to_owned());
    }
    if name.chars().count() > NAME_LETTERS {
        return Err(format!("That name is too long: {NAME_LETTERS} letters at most."));
    }
    Ok(name)
}

fn name_of_first(title_dir: &Path) -> String {
    // Its name decides nothing: without a readable one it has the usual one.
    read_mark(&title_dir.join(FOLDER).join(FIRST_NAME), HEAD_NAME, "name")
        .and_then(|name| clean_name(&name).map_err(|e| damaged(&e)))
        .unwrap_or_else(|_| xiaohu_core::i18n::text("saves.playthrough_first").to_owned())
}

/// The data folder of a playthrough other than the first, if it is there; else why not.
fn folder_there(title_dir: &Path, id: &str) -> Result<PathBuf, String> {
    if !is_id(id) {
        return Err("there is no playthrough of that kind".to_owned());
    }
    let folder = folder_of(title_dir, id);
    match std::fs::metadata(&folder) {
        Ok(meta) if meta.is_dir() => Ok(folder),
        Ok(_) => Err(format!("{} is no folder", folder.display())),
        Err(e) => Err(format!("its folder {} cannot be read: {e}", folder.display())),
    }
}

/// The name of a playthrough that can be chosen; else why it cannot.
fn usable(title_dir: &Path, id: &str) -> Result<String, String> {
    if id == FIRST {
        return Ok(name_of_first(title_dir));
    }
    let file = folder_there(title_dir, id)?.join(NAME);
    read_mark(&file, HEAD_NAME, "name")
        .and_then(|name| clean_name(&name).map_err(|e| damaged(&e)))
        .map_err(|e| format!("its name file {} cannot be read: {e}", file.display()))
}

/// The ids of all but the first, oldest first.
fn others(title_dir: &Path) -> io::Result<Vec<String>> {
    let entries = match std::fs::read_dir(title_dir.join(FOLDER)) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry?;
        if let Some(id) = entry.file_name().to_str().filter(|id| is_id(id))
            // Followed: the player may have put it on another drive.
            && std::fs::metadata(entry.path()).is_ok_and(|meta| meta.is_dir())
        {
            found.push(id.to_owned());
        }
    }
    found.sort();
    Ok(found)
}

/// The playthrough the next start of `title_id` plays. Reads only, and never fails:
/// in doubt it is the first one, with the reason.
pub fn chosen(data_dir: &Path, title_id: &str) -> Chosen {
    chosen_when(enabled(), data_dir, title_id)
}

/// [`chosen`], with the switch as `on` says.
pub fn chosen_when(on: bool, data_dir: &Path, title_id: &str) -> Chosen {
    let title_dir = data_dir.join(title_id);
    let first = |trouble: Option<String>| Chosen {
        id: FIRST.to_owned(),
        name: name_of_first(&title_dir),
        data_dir: data_dir.to_path_buf(),
        trouble,
    };
    let file = title_dir.join(FOLDER).join(CHOSEN);
    let id = match read_mark(&file, HEAD_CHOSEN, "playthrough") {
        Ok(id) => id,
        Err(_) if !on => return first(None),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return first(match others(&title_dir) {
                Ok(others) if others.is_empty() => None,
                Ok(_) => Some(format!("{} is missing", file.display())),
                Err(e) => Some(format!("the folder of the playthroughs cannot be read: {e}")),
            });
        }
        Err(e) => return first(Some(format!("{} cannot be read: {e}", file.display()))),
    };
    if id == FIRST {
        return first(None);
    }
    if !on {
        return first(Some("playthroughs are switched off, XIAOHU_PLAYTHROUGHS".to_owned()));
    }
    match folder_there(&title_dir, &id) {
        // Its name is for the eye alone: a lost one never leads to the saves of another.
        Ok(data_dir) => Chosen {
            data_dir,
            name: usable(&title_dir, &id).unwrap_or_else(|_| id.clone()),
            id,
            trouble: None,
        },
        Err(why) => first(Some(why)),
    }
}

/// The folder among `picked`'s that has the saves of the playthrough `id` in a copy of a
/// title's folder made with several of them (a backup of the launcher's, another install).
/// `Ok(None)`: there is only one playthrough in it. `Err`: there are several, not this one.
pub fn in_a_copy(picked: &Path, title_id: &str, id: &str) -> Result<Option<PathBuf>, ()> {
    let places = [picked.to_path_buf(), picked.join(title_id), picked.join("data").join(title_id)];
    let Some(title_dir) = places.iter().find(|dir| others(dir).is_ok_and(|ids| !ids.is_empty())) else {
        return Ok(None);
    };
    if id == FIRST {
        return Ok(None);
    }
    let folder = folder_of(title_dir, id);
    if folder.is_dir() { Ok(Some(folder)) } else { Err(()) }
}

fn is_slot(container: &str) -> bool {
    container.get(..4).is_some_and(|kind| kind.eq_ignore_ascii_case("SARC"))
}

/// How many saves are in `saves`, and when the newest file of the player's was written.
fn look_at(saves: &Path, title_id: &str) -> (usize, Option<SystemTime>) {
    fn newest(dir: &Path) -> Option<SystemTime> {
        std::fs::read_dir(dir)
            .ok()?
            .flatten()
            .filter_map(|entry| match entry.file_type() {
                Ok(kind) if kind.is_dir() => newest(&entry.path()),
                Ok(_) => entry.metadata().ok()?.modified().ok(),
                Err(_) => None,
            })
            .max()
    }
    let ours = saves.join(save_share::default_user()).join(save_share::scid_for_title(title_id));
    let (mut slots, mut last) = (0, None);
    for entry in std::fs::read_dir(ours).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_common(&name) || !name.contains('~') || name.contains('.') {
            continue;
        }
        if is_slot(&name) && crate::modules::xgamesave::holds_a_save(&entry.path()).unwrap_or(true) {
            slots += 1;
        }
        last = last.max(newest(&entry.path()));
    }
    (slots, last)
}

/// Every playthrough, the first one first, then in the order they were made.
pub fn list(data_dir: &Path, title_id: &str) -> io::Result<Vec<Listed>> {
    let title_dir = data_dir.join(title_id);
    let line = |id: &str, name: Option<String>, data: &Path| {
        let (saves, last_played) = look_at(&data.join(title_id).join("saves"), title_id);
        Listed { id: id.to_owned(), name, saves, last_played }
    };
    let mut all = vec![line(FIRST, Some(name_of_first(&title_dir)), data_dir)];
    for id in others(&title_dir)? {
        all.push(line(&id, usable(&title_dir, &id).ok(), &folder_of(&title_dir, &id)));
    }
    Ok(all)
}

/// Where a test stops the work as a crash would: nothing is cleared up after it.
fn step() -> Result<(), String> {
    #[cfg(test)]
    if tests::cut_here() {
        return Err("cut".to_owned());
    }
    Ok(())
}

/// No game runs on `data_dir` and none starts while this is held: a start waits for it,
/// and reads afterwards which playthrough it plays.
fn alone(data_dir: &Path) -> Result<save_share::SavesInUse, String> {
    match save_share::import_beside_no_game(data_dir) {
        Ok(Some(held)) => Ok(held),
        Ok(None) => Err("The game is running (or an import of saves is). Close it first.".to_owned()),
        Err(e) => Err(format!("The saves could not be locked: {e}. Nothing was changed.")),
    }
}

fn choose_in(title_dir: &Path, id: &str) -> Result<(), String> {
    write_mark(&title_dir.join(FOLDER).join(CHOSEN), HEAD_CHOSEN, "playthrough", id)
        .map_err(|e| format!("The choice could not be written: {e}. The playthrough of before stays."))
}

fn refuse_same_name(title_dir: &Path, name: &str, but: &str) -> Result<(), String> {
    let same = |other: &str| other.to_lowercase() == name.to_lowercase();
    let ids = others(title_dir).map_err(|e| format!("The playthroughs cannot be read: {e}"))?;
    let taken = std::iter::once(FIRST.to_owned())
        .chain(ids)
        .filter(|id| id != but)
        .any(|id| usable(title_dir, &id).is_ok_and(|other| same(&other)));
    if taken { Err(format!("There is a playthrough called {name} already.")) } else { Ok(()) }
}

/// Takes away what a cut-off [`make`] left. Never more than its own name file and empty
/// folders: a folder with anything else in it stays.
fn sweep(root: &Path, title_id: &str) {
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().starts_with(STAGED) {
            let dir = entry.path();
            let _ = std::fs::remove_dir(dir.join(title_id));
            if std::fs::read_dir(&dir).is_ok_and(|left| left.flatten().all(|e| e.file_name() == NAME)) {
                let _ = std::fs::remove_file(dir.join(NAME));
                let _ = std::fs::remove_dir(&dir);
            }
        }
    }
}

/// Makes a playthrough without a save in it and chooses it. Returns its id.
pub fn make(data_dir: &Path, title_id: &str, name: &str) -> Result<String, String> {
    let name = clean_name(name)?;
    let _alone = alone(data_dir)?;
    let title_dir = data_dir.join(title_id);
    let root = title_dir.join(FOLDER);
    refuse_same_name(&title_dir, &name, "")?;
    let failed = |e: io::Error| format!("The playthrough could not be made: {e}. Your saves are as they were.");
    std::fs::create_dir_all(&root).map_err(failed)?;
    sweep(&root, title_id);
    // From here on a missing choice means a lost one.
    if matches!(root.join(CHOSEN).try_exists(), Ok(false)) && others(&title_dir).is_ok_and(|ids| ids.is_empty()) {
        choose_in(&title_dir, FIRST)?;
    }
    step()?;
    let staged = root.join(format!("{STAGED}{}", std::process::id()));
    std::fs::create_dir(&staged).map_err(failed)?;
    step()?;
    std::fs::create_dir(staged.join(title_id)).map_err(failed)?;
    write_mark(&staged.join(NAME), HEAD_NAME, "name", &name).map_err(failed)?;
    step()?;
    let stamp: String = save_share::stamp().chars().filter(|c| c.is_ascii_digit() || *c == ' ').collect();
    let base = format!("p{}", stamp.replace(' ', "-"));
    let id = std::iter::once(base.clone())
        .chain((1..1000).map(|n| format!("{base}-{n}")))
        .find(|id| matches!(std::fs::symlink_metadata(root.join(id)), Err(e) if e.kind() == io::ErrorKind::NotFound))
        .ok_or_else(|| failed(io::ErrorKind::AlreadyExists.into()))?;
    save_share::rename_folder(&staged, &root.join(&id)).map_err(failed)?;
    step()?;
    choose_in(&title_dir, &id)?;
    Ok(id)
}

/// The next start plays `id`.
pub fn choose(data_dir: &Path, title_id: &str, id: &str) -> Result<(), String> {
    let _alone = alone(data_dir)?;
    let title_dir = data_dir.join(title_id);
    usable(&title_dir, id)
        .map_err(|why| format!("That playthrough cannot be chosen: {why}. Give it a name first if only that is missing."))?;
    if id == FIRST && !title_dir.join(FOLDER).is_dir() {
        return Ok(());
    }
    step()?;
    choose_in(&title_dir, id)
}

/// Gives `id` another name, also one whose name file is lost.
pub fn rename(data_dir: &Path, title_id: &str, id: &str, name: &str) -> Result<(), String> {
    let name = clean_name(name)?;
    let _alone = alone(data_dir)?;
    let title_dir = data_dir.join(title_id);
    refuse_same_name(&title_dir, &name, id)?;
    let failed = |e: io::Error| format!("The name could not be written: {e}. The old one stays.");
    let file = if id == FIRST {
        std::fs::create_dir_all(title_dir.join(FOLDER)).map_err(failed)?;
        title_dir.join(FOLDER).join(FIRST_NAME)
    } else if is_id(id) && folder_of(&title_dir, id).is_dir() {
        folder_of(&title_dir, id).join(NAME)
    } else {
        return Err("There is no such playthrough.".to_owned());
    };
    write_mark(&file, HEAD_NAME, "name", &name).map_err(failed)
}

/// The name of the playthrough this process plays, where there is more than one.
static PLAYED: OnceLock<Option<String>> = OnceLock::new();

/// Set once, by the start.
pub fn plays(chosen: &Chosen, data_dir: &Path, title_id: &str) {
    let several = others(&data_dir.join(title_id)).is_ok_and(|ids| !ids.is_empty());
    let _ = PLAYED.set((enabled() && several).then(|| chosen.name.clone()));
}

/// For the menu: `None` where the player has not made a second one.
pub fn played() -> Option<&'static str> {
    PLAYED.get()?.as_deref()
}

/// `name` as a part of a file's name.
pub(crate) fn in_a_file_name(name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c })
        .collect();
    safe.trim_end_matches(['.', ' ']).to_owned()
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    const TITLE: &str = save_share::DEFAULT_TITLE_ID;
    const PLAYER: &str = "Player~333dc56ddffd8ea0";
    const SLOT_0: &str = "SARC0000~f3a9b4e1a0576c96";
    const SLOT_15: &str = "SARC0015~f3ad35e1a05a7da0";
    const SETTINGS: &str = "SettingsProfileSettings~0b4e25fca06268d0";

    thread_local! {
        /// How many steps of [`step`] still go through; `u32::MAX`: all.
        static STEPS: Cell<u32> = const { Cell::new(u32::MAX) };
    }

    pub(super) fn cut_here() -> bool {
        STEPS.with(|left| match left.get() {
            u32::MAX => false,
            0 => true,
            n => {
                left.set(n - 1);
                false
            }
        })
    }

    struct Home(PathBuf);

    impl Home {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU32 = AtomicU32::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("xiaohu-playthroughs-{label}-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        /// A data folder with saves in it, as a version without playthroughs left it.
        fn with_saves(label: &str) -> Self {
            let home = Self::new(label);
            for (container, text) in
                [(PLAYER, "player"), (SLOT_0, "slot 0"), (SLOT_15, "100 hours"), (SETTINGS, "settings")]
            {
                save(&home.0, container, 7, text);
            }
            home
        }

        fn chosen(&self) -> Chosen {
            chosen_when(true, &self.0, TITLE)
        }

        fn mark(&self, name: &str) -> PathBuf {
            self.0.join(TITLE).join(FOLDER).join(name)
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn save(data: &Path, container: &str, version: u32, text: &str) {
        let dir = data
            .join(TITLE)
            .join("saves")
            .join(save_share::default_user())
            .join(save_share::scid_for_title(TITLE))
            .join(container)
            .join(format!("v{version}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("0"), text).unwrap();
        let mut manifest = Vec::new();
        for part in [container.split('~').next().unwrap(), "", "data"] {
            manifest.extend_from_slice(&(part.len() as u32).to_le_bytes());
            manifest.extend_from_slice(part.as_bytes());
        }
        std::fs::write(dir.join("manifest"), manifest).unwrap();
    }

    /// Every file below `dir` with its bytes and its time.
    fn files(dir: &Path) -> BTreeMap<PathBuf, (Vec<u8>, SystemTime)> {
        let mut found = BTreeMap::new();
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                found.extend(files(&path));
            } else {
                let time = entry.metadata().unwrap().modified().unwrap();
                found.insert(path.clone(), (std::fs::read(path).unwrap(), time));
            }
        }
        found
    }

    #[test]
    fn without_it_used_nothing_is_read_or_made_elsewhere() {
        let home = Home::with_saves("unused");
        let before = files(&home.0);
        for on in [false, true] {
            let chosen = chosen_when(on, &home.0, TITLE);
            assert!(chosen.is_first() && chosen.trouble.is_none());
            assert_eq!(chosen.data_dir, home.0);
        }
        let all = list(&home.0, TITLE).unwrap();
        assert_eq!((all.len(), all[0].saves), (1, 2));
        assert!(all[0].last_played.is_some());
        assert_eq!(files(&home.0), before);
        assert!(!home.0.join(TITLE).join(FOLDER).exists());
        // The first one chosen again: still nothing.
        choose(&home.0, TITLE, FIRST).unwrap();
        assert!(!home.0.join(TITLE).join(FOLDER).exists());
    }

    #[test]
    fn the_first_ones_saves_never_change() {
        let home = Home::with_saves("whole");
        let saves = home.0.join(TITLE).join("saves");
        let before = files(&saves);
        let second = make(&home.0, TITLE, "Second").unwrap();
        let chosen = home.chosen();
        assert_eq!((chosen.id.as_str(), chosen.name.as_str(), &chosen.trouble), (second.as_str(), "Second", &None));
        assert_eq!(chosen.data_dir, home.0.join(TITLE).join(FOLDER).join(&second));
        assert!(!chosen.data_dir.join(TITLE).join("saves").exists(), "a new one has no save");
        save(&chosen.data_dir, SLOT_15, 1, "a new game");
        rename(&home.0, TITLE, &second, "Second, again").unwrap();
        rename(&home.0, TITLE, FIRST, "The long one").unwrap();
        let all = list(&home.0, TITLE).unwrap();
        let shown: Vec<_> = all.iter().map(|l| (l.name.as_deref().unwrap(), l.saves)).collect();
        assert_eq!(shown, [("The long one", 2), ("Second, again", 1)]);
        choose(&home.0, TITLE, FIRST).unwrap();
        assert_eq!((home.chosen().data_dir, home.chosen().trouble), (home.0.clone(), None));
        choose(&home.0, TITLE, &second).unwrap();
        assert_eq!(home.chosen().id, second);
        assert_eq!(files(&saves), before);
    }

    #[test]
    fn a_cut_at_any_step_leaves_the_old_choice_or_the_new_one() {
        for steps in 0..5 {
            let home = Home::with_saves("cut");
            let saves = files(&home.0.join(TITLE).join("saves"));
            let old = make(&home.0, TITLE, "Old").unwrap();
            STEPS.set(steps);
            let made = make(&home.0, TITLE, "New");
            STEPS.set(u32::MAX);
            assert_eq!(made.is_ok(), steps == 4, "{steps}");
            let chosen = home.chosen();
            assert_eq!(chosen.trouble, None, "{steps}");
            assert_eq!(chosen.id, made.unwrap_or(old), "{steps}");
            assert_eq!(files(&home.0.join(TITLE).join("saves")), saves);
            // The next one clears up, and nothing is in its way.
            let again = make(&home.0, TITLE, "Newer").unwrap();
            assert_eq!(home.chosen().id, again);
            let left: Vec<_> = std::fs::read_dir(home.0.join(TITLE).join(FOLDER)).unwrap().flatten().collect();
            assert!(left.iter().all(|e| !e.file_name().to_string_lossy().starts_with(STAGED)), "{left:?}");
        }
        // The very first one, cut off once its folder is there: the first is played, without a word.
        let home = Home::with_saves("cut-first");
        STEPS.set(3);
        assert!(make(&home.0, TITLE, "New").is_err());
        STEPS.set(u32::MAX);
        assert_eq!((home.chosen().id.as_str(), home.chosen().trouble), (FIRST, None));
    }

    #[test]
    fn a_choice_cut_short_is_told() {
        let home = Home::with_saves("torn");
        let second = make(&home.0, TITLE, "Second").unwrap();
        {
            let file = home.mark(CHOSEN);
            let whole = std::fs::read(&file).unwrap();
            let mut told = 0;
            for len in 0..whole.len() {
                std::fs::write(&file, &whole[..len]).unwrap();
                let chosen = home.chosen();
                if chosen.trouble.is_some() {
                    assert!(chosen.is_first() && chosen.data_dir == home.0);
                    told += 1;
                } else {
                    // Only the line break behind the last word is missing.
                    assert!(chosen.id == second && len + 2 >= whole.len(), "{len}");
                }
            }
            assert!(told >= whole.len() - 2);
            // What a power cut leaves of a file at times.
            for bytes in [vec![0; whole.len()], b"\xff\xfe\x00".to_vec(), b"playthrough=..\\..\\x".to_vec()] {
                std::fs::write(&file, bytes).unwrap();
                assert!(home.chosen().is_first() && home.chosen().trouble.is_some());
            }
            std::fs::remove_file(&file).unwrap();
            assert!(home.chosen().is_first() && home.chosen().trouble.is_some(), "missing");
            // A half-written new one beside it changes nothing.
            std::fs::write(&file, &whole).unwrap();
            std::fs::write(file.with_extension("txt.1.0.new"), &whole[..9]).unwrap();
            assert_eq!((home.chosen().id, home.chosen().trouble), (second.clone(), None));
        }
        // As Notepad saves it.
        let whole = std::fs::read_to_string(home.mark(CHOSEN)).unwrap();
        std::fs::write(home.mark(CHOSEN), format!("\u{feff}{}", whole.replace('\r', ""))).unwrap();
        assert_eq!(home.chosen().id, second);
        // Its folder is gone.
        std::fs::rename(home.mark(&second), home.0.join("elsewhere")).unwrap();
        assert!(home.chosen().is_first() && home.chosen().trouble.is_some());
    }

    /// Whatever becomes of the file with its name, the chosen one's saves are played.
    #[test]
    fn a_lost_name_never_leads_to_other_saves() {
        let home = Home::with_saves("lost-name");
        let second = make(&home.0, TITLE, "Second").unwrap();
        let file = home.mark(&second).join(NAME);
        let whole = std::fs::read(&file).unwrap();
        let played = || {
            let chosen = home.chosen();
            assert_eq!((chosen.id.as_str(), chosen.trouble), (second.as_str(), None));
            assert_eq!(chosen.data_dir, home.mark(&second));
            chosen.name
        };
        for len in 0..whole.len() - 2 {
            std::fs::write(&file, &whole[..len]).unwrap();
            assert_eq!(played(), second, "{len}");
        }
        std::fs::write(&file, vec![0; whole.len()]).unwrap();
        assert_eq!(played(), second);
        std::fs::remove_file(&file).unwrap();
        assert_eq!(played(), second);
        rename(&home.0, TITLE, &second, "Found").unwrap();
        assert_eq!(played(), "Found");
        // Its folder deleted by hand: told, and the first one can be chosen again.
        std::fs::remove_dir_all(home.mark(&second)).unwrap();
        assert!(home.chosen().trouble.is_some());
        choose(&home.0, TITLE, FIRST).unwrap();
        assert_eq!((home.chosen().trouble, home.chosen().data_dir), (None, home.0.clone()));
    }

    #[test]
    fn a_lost_name_is_mended_by_a_new_one() {
        let home = Home::with_saves("name");
        let second = make(&home.0, TITLE, "Second").unwrap();
        save(&home.chosen().data_dir, SLOT_15, 3, "theirs");
        std::fs::write(home.mark(&second).join(NAME), "").unwrap();
        let line = list(&home.0, TITLE).unwrap().pop().unwrap();
        assert_eq!((line.id.as_str(), line.name, line.saves), (second.as_str(), None, 1));
        choose(&home.0, TITLE, FIRST).unwrap();
        assert!(choose(&home.0, TITLE, &second).is_err());
        assert!(home.chosen().is_first());
        rename(&home.0, TITLE, &second, "Second").unwrap();
        choose(&home.0, TITLE, &second).unwrap();
        assert_eq!((home.chosen().name.as_str(), home.chosen().trouble), ("Second", None));
    }

    #[test]
    fn nothing_changes_while_the_game_runs_and_two_at_once_leave_a_whole_state() {
        let home = Home::with_saves("lock");
        let second = make(&home.0, TITLE, "Second").unwrap();
        let game = save_share::play_with_saves(&home.0, std::time::Duration::ZERO).unwrap().unwrap();
        let before = files(&home.0);
        assert!(make(&home.0, TITLE, "Third").is_err());
        assert!(choose(&home.0, TITLE, FIRST).is_err());
        assert!(rename(&home.0, TITLE, &second, "x").is_err());
        assert_eq!(files(&home.0), before);
        assert_eq!(home.chosen().id, second, "a start reads it with the saves held");
        drop(game);
        let made: Vec<String> = std::thread::scope(|scope| {
            let all: Vec<_> = (0..8)
                .map(|n| scope.spawn({
                    let data = &home.0;
                    move || make(data, TITLE, &format!("At once {n}")).ok()
                }))
                .collect();
            all.into_iter().filter_map(|t| t.join().unwrap()).collect()
        });
        assert!(!made.is_empty());
        assert_eq!(others(&home.0.join(TITLE)).unwrap().len(), 1 + made.len());
        let chosen = home.chosen();
        assert!(chosen.trouble.is_none() && made.contains(&chosen.id));
    }

    #[test]
    fn names_of_all_kinds() {
        let home = Home::new("names");
        for name in [
            "Zweiter Lauf \u{fc}\u{e9}", "\u{421}\u{435}\u{440}\u{433}\u{435}\u{439}", "\u{7b2c}\u{4e8c}\u{5468}\u{76ee}",
            "\u{1f697}\u{1f3dd}", "\u{639}\u{631}\u{628}\u{64a}", "CON", "a=b", "end", "--name", "\"x\" \\", "..", "first",
            "C:\\x|y?*",
        ] {
            let id = make(&home.0, TITLE, name).unwrap();
            assert_eq!((home.chosen().id, home.chosen().name.as_str()), (id, name));
            assert!(make(&home.0, TITLE, &name.to_uppercase()).is_err(), "twice {name}");
        }
        let id = make(&home.0, TITLE, "  two\r\nlines\u{202e}\u{0}  ").unwrap();
        assert_eq!(home.chosen().name, "two lines");
        for bad in ["", " \t ", "\u{202e}", &"x".repeat(NAME_LETTERS + 1)] {
            assert!(make(&home.0, TITLE, bad).is_err() && rename(&home.0, TITLE, &id, bad).is_err());
        }
        assert_eq!(home.chosen().name, "two lines");
        assert_eq!(in_a_file_name("a/b:c. "), "a_b_c");
        for id in ["", "p", "..", "p20261226-13371", "p20261226-133712-", "p20261226-133712-1-2", "p20261226-133712\\..", "first"] {
            assert!(!is_id(id), "{id}");
        }
        assert!(is_id("p20261226-133712") && is_id("p20261226-133712-12"));
    }

    #[test]
    fn switched_off_it_plays_the_first_and_says_so_once_another_was_chosen() {
        let home = Home::with_saves("off");
        make(&home.0, TITLE, "Second").unwrap();
        let off = chosen_when(false, &home.0, TITLE);
        assert!(off.is_first() && off.trouble.is_some() && off.data_dir == home.0);
        choose(&home.0, TITLE, FIRST).unwrap();
        assert_eq!(chosen_when(false, &home.0, TITLE).trouble, None);
    }

    #[test]
    fn a_long_path_and_a_folder_moved_to_another_place() {
        let home = Home::new("long");
        let deep = home.0.join("a".repeat(120)).join("b".repeat(120)).join("c".repeat(60));
        std::fs::create_dir_all(&deep).unwrap();
        save(&deep, SLOT_0, 1, "deep");
        let id = make(&deep, TITLE, "Deep").unwrap();
        let chosen = chosen_when(true, &deep, TITLE);
        assert_eq!((chosen.id.as_str(), chosen.trouble), (id.as_str(), None));
        save(&chosen.data_dir, SLOT_15, 1, "deeper");
        let saves: Vec<_> = list(&deep, TITLE).unwrap().iter().map(|l| l.saves).collect();
        assert_eq!(saves, [1, 1]);
    }

    /// `XIAOHU_TEST_SAVES`: a folder with a real `saves` in it. Only its copy is used.
    #[test]
    fn real_saves_stay_as_they_are() {
        let Some(from) = std::env::var_os("XIAOHU_TEST_SAVES").map(PathBuf::from) else { return };
        fn copy(from: &Path, to: &Path) {
            std::fs::create_dir_all(to).unwrap();
            for entry in std::fs::read_dir(from).unwrap().flatten() {
                let to = to.join(entry.file_name());
                if entry.path().is_dir() { copy(&entry.path(), &to) } else { std::fs::copy(entry.path(), to).map(drop).unwrap() }
            }
        }
        let home = Home::new("real");
        copy(&from, &home.0.join(TITLE));
        let before = files(&home.0);
        assert!(list(&home.0, TITLE).unwrap()[0].saves > 0);
        let second = make(&home.0, TITLE, "Second").unwrap();
        choose(&home.0, TITLE, FIRST).unwrap();
        choose(&home.0, TITLE, &second).unwrap();
        let after = files(&home.0);
        assert!(before.iter().all(|(path, was)| after.get(path) == Some(was)));
        assert!(after.keys().filter(|path| !before.contains_key(*path)).all(|path| {
            path.starts_with(home.0.join(TITLE).join(FOLDER)) || path.ends_with(".saves-in-use")
        }));
    }
}
