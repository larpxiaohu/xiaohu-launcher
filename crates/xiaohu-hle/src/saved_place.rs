//! Where the player stood when a save was made (`XIAOHU_SAVED_PLACE`): kept beside the title's
//! saves, never in them.
//!
//! The title's own load puts the player at a spawn point near the place of the save. What it
//! needs to be put back is noted here: `apps/xiaohu` `saved_place.rs` says several times a second
//! where the player stands ([`stands`]); when the title hands over a save of one of the player's
//! own slots, that is taken ([`taken`]) and, once the save is on the drive, written to a small
//! file named after the save's own bytes ([`written`]). A save is only ever given the place that
//! was written for these very bytes ([`read`]): an older one or a foreign one has none, and stays
//! the title's.
//!
//! An autosave that was asked for here (`crate::fresh_autosave`) is made while the player walks on,
//! and up to a second passes from the title's look at them to the save it hands over. So all the
//! places of the last seconds are kept for it ([`Known::Trail`]); the load, which begins at the
//! very place in the save, tells which of them it was. The autosaves the title makes by itself,
//! after a mission above all, keep the title's own way.
//!
//! The save itself is passed on as the title made it, and nothing here reads what is in it.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// The blob of a save that holds the game.
const DATA: &str = "Save Game Data";
/// The player's own slots are `SARC0000` to this; the one after it is the autosave.
const LAST_OWN_SLOT: u32 = 14;
/// So many places are kept, the newest: also those of saves that went into a backup.
const KEPT: usize = 200;
/// The same for autosaves: there is one slot and its ten copies. Counted apart, so that they
/// never push out the place of a save of the player's own.
const KEPT_AUTO: usize = 30;
const HEAD: &str = "xiaohu saved place 1";
const ENDING: &str = "place";
const ENDING_AUTO: &str = "autosave-place";
/// So many looks at the player are remembered: five seconds of them.
const TRAIL: usize = 25;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Mode {
    Off = 0,
    /// Notes the places and says what a load would do; moves nobody.
    Watch = 1,
    On = 2,
    /// Also saves without a place of ours: by the place the title's own load begins with.
    All = 3,
}

impl Mode {
    pub fn parse(word: &str) -> Option<Mode> {
        match word.trim().trim_matches('"').trim().to_ascii_lowercase().as_str() {
            "" | "0" | "off" | "false" | "no" => Some(Mode::Off),
            "watch" => Some(Mode::Watch),
            "1" | "on" | "true" | "yes" => Some(Mode::On),
            "all" => Some(Mode::All),
            _ => None,
        }
    }
}

/// A place somebody can be put back to: on foot, on firm ground.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Stand {
    /// The character's middle, as the title tells it: about a metre above the ground.
    pub at: [f32; 3],
    /// Radians, the title's.
    pub heading: f32,
    /// The height of the ground below.
    pub ground: f32,
    /// The number of the character's name.
    pub character: u32,
}

/// What is known of the place of a save.
#[derive(Clone, PartialEq, Debug)]
pub enum Known {
    Stand(Stand),
    /// Where they stood in the last seconds before an autosave, the oldest first.
    Trail(Vec<Stand>),
    /// No place to go back to, and why.
    None(String),
    /// Nothing was written for it.
    NoFile,
}

/// A save the title has read.
#[derive(Clone, Debug)]
pub struct Loaded {
    pub slot: String,
    pub known: Known,
    pub at: Instant,
}

static MODE: AtomicU8 = AtomicU8::new(Mode::Off as u8);
static BASE: AtomicUsize = AtomicUsize::new(0);
static FOLDER: OnceLock<PathBuf> = OnceLock::new();
type Look = Result<Stand, &'static str>;
/// What [`stands`] was told last, the newest at the end.
static SEEN: Mutex<VecDeque<Look>> = Mutex::new(VecDeque::new());
static LOADED: Mutex<Option<Loaded>> = Mutex::new(None);

pub fn mode() -> Mode {
    match MODE.load(Relaxed) {
        1 => Mode::Watch,
        2 => Mode::On,
        3 => Mode::All,
        _ => Mode::Off,
    }
}

/// From here on places are kept in `folder`. `base` is the mapped 1.0.2.1 image.
pub fn start(mode: Mode, folder: PathBuf, base: usize) {
    let _ = FOLDER.set(folder);
    BASE.store(base, Relaxed);
    MODE.store(mode as u8, Relaxed);
}

/// Where the player stands now, or why that is no place to go back to.
pub fn stands(now: Result<Stand, &'static str>) {
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() == TRAIL {
        seen.pop_front();
    }
    seen.push_back(now);
}

/// The world is being loaded: what was seen of the one before no longer holds.
pub fn forget() {
    SEEN.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// The save the title read last, once.
pub fn take_loaded() -> Option<Loaded> {
    LOADED.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// Whether this is one of the player's own slots; `None`: it is no game at all.
fn own_slot(container: &str) -> Option<bool> {
    let number = container.strip_prefix("SARC")?;
    if number.len() != 4 || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(number.parse::<u32>().ok()? <= LAST_OWN_SLOT)
}

fn far(a: [f32; 3], b: [f32; 3]) -> (f32, f32) {
    ((a[0] - b[0]).hypot(a[1] - b[1]), (a[2] - b[2]).abs())
}

/// The place for a save made now. `real`: where the title has the player at this moment; what
/// the scripts' side saw last can be older, as it stands still in a menu.
fn place_now(seen: Option<Result<Stand, &str>>, real: Option<[f32; 3]>) -> Known {
    let none = |why: &str| Known::None(why.to_owned());
    let (Some(seen), Some(real)) = (seen, real) else {
        return none("the player's place is not known");
    };
    match seen {
        Ok(stand) => {
            let (flat, up) = far(stand.at, real);
            if flat <= 1.5 && up <= 0.7 {
                Known::Stand(stand)
            } else {
                none("the player was moved just then")
            }
        }
        Err(why) => none(why),
    }
}

/// The places for an autosave made now, from what was `seen`. In a vehicle, a mission, the water
/// or the air at the end: none, whatever was before.
fn trail<'a>(seen: impl DoubleEndedIterator<Item = &'a Look> + Clone) -> Known {
    match seen.clone().next_back() {
        Some(Ok(_)) => Known::Trail(seen.filter_map(|look| look.ok()).collect()),
        Some(Err(why)) => Known::None((*why).to_owned()),
        None => Known::None("the player's place is not known".to_owned()),
    }
}

/// The title hands over an update of `container`: the place for it, if it is a game. On the
/// title's thread, at that moment.
pub(crate) fn taken(container: &str) -> Option<Known> {
    if mode() == Mode::Off {
        return None;
    }
    if !own_slot(container)? {
        if !crate::fresh_autosave::asked() {
            return Some(Known::None("an autosave the title made by itself".to_owned()));
        }
        return Some(trail(SEEN.lock().unwrap_or_else(|e| e.into_inner()).iter()));
    }
    let base = BASE.load(Relaxed);
    // SAFETY: `start` was given the mapped image of the build the reads are for.
    let real = (base != 0).then(|| unsafe { crate::vehicle::player_at(base) }).flatten();
    let seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    Some(place_now(seen.back().copied(), real.map(|at| at.map(|v| v as f32))))
}

/// That save is on the drive. `blobs`: what the update wrote.
pub(crate) fn written(container: &str, known: &Known, blobs: &[(String, Option<Vec<u8>>)]) {
    let data = blobs.iter().rev().find(|(name, _)| name == DATA);
    let (Some(folder), Some((_, Some(data)))) = (FOLDER.get(), data) else {
        return;
    };
    let save = blake3::hash(data).to_hex();
    let short = &save[..16];
    match (keep(folder, container, &save, known), known) {
        (Ok(()), Known::Stand(s)) => {
            tracing::info!(slot = container, save = short, "saved place: kept: {}", told(s))
        }
        (Ok(()), Known::Trail(places)) => tracing::info!(
            slot = container,
            save = short,
            places = places.len(),
            "saved place: kept for the autosave, the last one: {}",
            places.last().map_or(String::new(), told)
        ),
        (Ok(()), Known::None(why)) => {
            tracing::info!(slot = container, save = short, "saved place: none kept: {why}")
        }
        (Ok(()), Known::NoFile) => {}
        (Err(e), _) => tracing::warn!(
            slot = container,
            folder = %folder.display(),
            "saved place: not written, a load goes the title's own way: {e}"
        ),
    }
}

/// The title has read `blobs` of `container`.
pub(crate) fn read(container: &str, blobs: &[(String, Vec<u8>)]) {
    if mode() == Mode::Off {
        return;
    }
    let data = blobs.iter().find(|(name, _)| name == DATA);
    let (Some(_), Some((_, data))) = (own_slot(container), data) else {
        return;
    };
    let save = blake3::hash(data).to_hex();
    let known = FOLDER.get().map_or(Known::NoFile, |folder| look(folder, &save));
    let what = match &known {
        Known::Stand(s) => format!("its place is known: {}", told(s)),
        Known::Trail(places) => format!("its place is one of {} known", places.len()),
        Known::None(why) => format!("no place was kept: {why}"),
        Known::NoFile => "nothing was written for it".to_owned(),
    };
    tracing::info!(slot = container, save = &save[..16], "saved place: a save was read: {what}");
    let loaded = Loaded { slot: container.to_owned(), known, at: Instant::now() };
    *LOADED.lock().unwrap_or_else(|e| e.into_inner()) = Some(loaded);
}

/// For the log.
pub fn told(s: &Stand) -> String {
    let [x, y, z] = s.at;
    format!(
        "{x:.2} {y:.2} {z:.2}, heading {:.2}, ground {:.2}, character {:#010x}",
        s.heading, s.ground, s.character
    )
}

/// The file of a place, or of several. The numbers are written so that the same ones are read.
fn text(container: &str, save: &str, known: &Known) -> Option<String> {
    let place = |Stand { at: [x, y, z], heading, ground, character }: &Stand| {
        format!(
            "at {x:?} {y:?} {z:?}\nheading {heading:?}\nground {ground:?}\ncharacter {character:08x}\n"
        )
    };
    let body = match known {
        Known::Stand(stand) => place(stand),
        Known::Trail(places) if places.is_empty() => return None,
        Known::Trail(places) => format!("trail\n{}", places.iter().map(place).collect::<String>()),
        Known::None(why) => format!("none {why}\n"),
        Known::NoFile => return None,
    };
    Some(format!("{HEAD}\nslot {container}\nsave {save}\n{body}end\n"))
}

/// Reads [`text`] back; anything that is not whole or not for `save` is as good as no file.
fn parse(text: &str, save: &str) -> Option<Known> {
    let mut lines = text.lines();
    if lines.next()? != HEAD {
        return None;
    }
    lines.next()?.strip_prefix("slot ")?;
    if lines.next()?.strip_prefix("save ")? != save {
        return None;
    }
    let line = lines.next()?;
    if let Some(why) = line.strip_prefix("none ") {
        return (lines.next()? == "end").then(|| Known::None(why.to_owned()));
    }
    if line != "trail" {
        let stand = parse_stand(line, &mut lines)?;
        return (lines.next()? == "end").then_some(Known::Stand(stand));
    }
    let mut places = Vec::new();
    loop {
        match lines.next()? {
            "end" => return (!places.is_empty()).then_some(Known::Trail(places)),
            line => places.push(parse_stand(line, &mut lines)?),
        }
    }
}

/// One place: its line with `at`, and the three after it.
fn parse_stand<'a>(line: &str, lines: &mut impl Iterator<Item = &'a str>) -> Option<Stand> {
    let number = |v: &str| v.parse::<f32>().ok().filter(|v| v.is_finite());
    let mut at = line.strip_prefix("at ")?.split(' ').map(number);
    let place = [at.next()??, at.next()??, at.next()??];
    if at.next().is_some() {
        return None;
    }
    Some(Stand {
        at: place,
        heading: number(lines.next()?.strip_prefix("heading ")?)?,
        ground: number(lines.next()?.strip_prefix("ground ")?)?,
        character: u32::from_str_radix(lines.next()?.strip_prefix("character ")?, 16).ok()?,
    })
}

fn file(folder: &Path, save: &str, ending: &str) -> PathBuf {
    folder.join(format!("{}.{ending}", &save[..32]))
}

/// By the bytes alone: a copy of an autosave may have come into another slot.
fn look(folder: &Path, save: &str) -> Known {
    let of = |ending| parse(&std::fs::read_to_string(file(folder, save, ending)).ok()?, save);
    of(ENDING).or_else(|| of(ENDING_AUTO)).unwrap_or(Known::NoFile)
}

fn keep(folder: &Path, container: &str, save: &str, known: &Known) -> std::io::Result<()> {
    let Some(text) = text(container, save, known) else {
        return Ok(());
    };
    std::fs::create_dir_all(folder)?;
    let new = folder.join(format!("{}.new", &save[..32]));
    std::fs::write(&new, text)?;
    let (ending, most) =
        if own_slot(container) == Some(false) { (ENDING_AUTO, KEPT_AUTO) } else { (ENDING, KEPT) };
    std::fs::rename(&new, file(folder, save, ending))?;
    thin(folder, ending, most);
    Ok(())
}

/// Only the newest `most` of this `ending` stay; other files are not looked at.
fn thin(folder: &Path, ending: &str, most: usize) {
    let Ok(all) = std::fs::read_dir(folder) else {
        return;
    };
    let mut ours: Vec<_> = all
        .flatten()
        .filter(|f| Path::new(&f.file_name()).extension().is_some_and(|e| e == ending))
        .filter_map(|f| Some((f.metadata().ok()?.modified().ok()?, f.path())))
        .collect();
    if ours.len() > most {
        ours.sort();
        for (_, old) in &ours[..ours.len() - most] {
            let _ = std::fs::remove_file(old);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HERE: Stand = Stand {
        at: [-2356.8594, -5706.05, 3.271],
        heading: 1.75,
        ground: 2.27,
        character: 0x257E_5BAC,
    };
    const SAVE: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn folder(tag: &str) -> PathBuf {
        let name = format!("xiaohu-saved-place-{tag}-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_place_is_read_back_as_it_was_and_only_for_its_save() {
        let dir = folder("back");
        assert_eq!(look(&dir, SAVE), Known::NoFile);
        keep(&dir, "SARC0003", SAVE, &Known::Stand(HERE)).unwrap();
        assert_eq!(look(&dir, SAVE), Known::Stand(HERE));
        // Same file name, another save.
        let other = SAVE[..32].to_owned() + &"f".repeat(32);
        assert_eq!(look(&dir, &other), Known::NoFile);
        keep(&dir, "SARC0003", SAVE, &Known::None("in a vehicle".into())).unwrap();
        assert_eq!(look(&dir, SAVE), Known::None("in a vehicle".into()));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_torn_or_changed_file_is_no_place() {
        let whole = text("SARC0003", SAVE, &Known::Stand(HERE)).unwrap();
        assert_eq!(parse(&whole, SAVE), Some(Known::Stand(HERE)));
        for cut in 0..whole.len() - 1 {
            assert_eq!(parse(&whole[..cut], SAVE), None, "cut at {cut}");
        }
        let changes =
            [("at -2356", "at NaN -2356"), ("ground 2.27", "ground inf"), ("place 1", "place 2")];
        for (from, to) in changes {
            assert_ne!(whole.replace(from, to), whole, "{from}");
            assert_eq!(parse(&whole.replace(from, to), SAVE), None, "{from}");
        }
    }

    #[test]
    fn an_autosave_has_the_places_of_the_last_seconds() {
        let walks: Vec<Look> = (0..4u8)
            .map(|i| Ok(Stand { at: [HERE.at[0] + f32::from(i), HERE.at[1], HERE.at[2]], ..HERE }))
            .collect();
        let all: Vec<Stand> = walks.iter().filter_map(|l| l.ok()).collect();
        assert_eq!(trail(walks.iter()), Known::Trail(all.clone()));
        // A jump on the way does no harm; a vehicle or a mission at the end does.
        let mut jumps = walks.clone();
        jumps.insert(2, Err("in the air"));
        assert_eq!(trail(jumps.iter()), Known::Trail(all.clone()));
        jumps.push(Err("in a vehicle"));
        assert_eq!(trail(jumps.iter()), Known::None("in a vehicle".into()));
        assert!(matches!(trail([].iter()), Known::None(_)));

        // Kept, read back, never half of it.
        let dir = folder("trail");
        keep(&dir, "SARC0015", SAVE, &Known::Trail(all.clone())).unwrap();
        assert_eq!(look(&dir, SAVE), Known::Trail(all.clone()));
        assert!(file(&dir, SAVE, ENDING_AUTO).exists() && !file(&dir, SAVE, ENDING).exists());
        let whole = text("SARC0015", SAVE, &Known::Trail(all)).unwrap();
        for cut in 0..whole.len() - 1 {
            assert_eq!(parse(&whole[..cut], SAVE), None, "cut at {cut}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn autosaves_push_out_no_place_of_the_players_own() {
        let dir = folder("apart");
        keep(&dir, "SARC0003", SAVE, &Known::Stand(HERE)).unwrap();
        for i in 1..KEPT_AUTO + 6 {
            // The files are named after the first half.
            let save = format!("{i:032x}{i:032x}");
            keep(&dir, "SARC0015", &save, &Known::None("in a vehicle".into())).unwrap();
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), KEPT_AUTO + 1);
        assert_eq!(look(&dir, SAVE), Known::Stand(HERE));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_autosave_is_told_from_the_players_own_slots() {
        assert_eq!(own_slot("SARC0000"), Some(true));
        assert_eq!(own_slot("SARC0014"), Some(true));
        assert_eq!(own_slot("SARC0015"), Some(false));
        for no_game in ["Player", "SettingsProfileSettings", "SARC", "SARC3", "SARC+003", "SARC00031"] {
            assert_eq!(own_slot(no_game), None, "{no_game}");
        }
    }

    #[test]
    fn the_place_of_a_save_is_where_the_title_has_the_player() {
        let moved = |x: f32| Some([HERE.at[0] + x, HERE.at[1], HERE.at[2]]);
        let none = |known| matches!(known, Known::None(_));
        assert_eq!(place_now(Some(Ok(HERE)), moved(0.3)), Known::Stand(HERE));
        assert!(none(place_now(Some(Ok(HERE)), moved(40.0))));
        assert!(none(place_now(Some(Ok(HERE)), None)));
        assert!(none(place_now(None, moved(0.0))));
        let sits = place_now(Some(Err("in a vehicle")), moved(0.0));
        assert_eq!(sits, Known::None("in a vehicle".into()));
    }

    #[test]
    fn old_places_go_and_other_files_stay() {
        let dir = folder("thin");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("notes.txt"), "the player's").unwrap();
        for i in 0..KEPT + 5 {
            std::fs::write(dir.join(format!("{i:04}.{ENDING}")), "x").unwrap();
        }
        // The clock of the drive may give several files one time: the new one must be the newest.
        std::thread::sleep(std::time::Duration::from_millis(50));
        keep(&dir, "SARC0000", SAVE, &Known::Stand(HERE)).unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), KEPT + 1);
        assert!(dir.join("notes.txt").exists());
        assert_eq!(look(&dir, SAVE), Known::Stand(HERE));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_words_of_the_switch() {
        assert_eq!(Mode::parse(""), Some(Mode::Off));
        assert_eq!(Mode::parse(" ON "), Some(Mode::On));
        assert_eq!(Mode::parse("\"watch\""), Some(Mode::Watch));
        assert_eq!(Mode::parse("all"), Some(Mode::All));
        assert_eq!(Mode::parse("maybe"), None);
    }
}
