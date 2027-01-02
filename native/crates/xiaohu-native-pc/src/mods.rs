//! Mods: programs of other people that the player wants inside the game (docs/MODS.md). Nothing of it happens by itself.
//!
//! There are two kinds, each with a switch of its own. Plain mods are the libraries (`.dll`, `.asi`) in `mods` beside the program; they are loaded here.
//! Plugins of VISE are in VISE's own folder; VISE loads them, and VISE is loaded by [`crate::vise`] alone. The switches are rows of the menu's own file,
//! with the player's settings (F1 > Mods), or variables. Nothing that lies in a folder of mods can switch anything on, and while a switch is off its
//! folder is not looked at. (One look is left: for the file `enabled` that switched VISE on in 4.1.2. Until the player has said yes or no to VISE here,
//! the start asks about it.)
//!
//! They come behind all of ours, before the game's first instruction, one after the other, `.dll` before `.asi`, each by name.
//! One that cannot be loaded is said in the log and left out; the game starts all the same. What is loaded is noted for the reports of crashes, and in a file that a good end takes away: where it is still
//! there, the next start asks whether to go without mods.
//!
//! No library is taken out again while the game runs: what it hooked would lead nowhere. Off, and gone, count from the next start.
//!
//! The list, adding, switching and removing are by Neo664evr (pull request 16), joined here with our own work.
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SetThreadErrorMode};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows_sys::Win32::UI::WindowsAndMessaging::{IDYES, MB_DEFBUTTON2, MB_ICONQUESTION, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO, MessageBoxW};
use xiaohu_native_core::i18n;
use xiaohu_native_loader::{mod_cost, note_loaded_mods};
use xiaohu_native_pe::ImageInfo;

use crate::vise::{self, NO_MODS, is_a_file, is_on};

mod pack;
pub(crate) use pack::is_valid_dgtex_header;
pub(crate) use pack::Progress as PackProgress;

/// `1`: plain mods are wanted, all else: they are not. It goes before the menu's switch.
pub(crate) const PLAIN: &str = "XIAOHU_NATIVE_MODS";
/// On by itself where plain mods are on (`0`: as before, all by name): `.dll` files are loaded before `.asi` files, for these often lean on one of them,
/// and "Add mod..." brings the folder of the mod's name along.
const SMART_ORDER: &str = "XIAOHU_NATIVE_MODS_SMART_ORDER";
/// On by itself where Native brings textures of mods (`0`: only single files): those in the packages of VISE come with them, for VISE's own plugin finds no way in then.
const PACKAGES: &str = "XIAOHU_NATIVE_MOD_TEXTURES_PACKAGES";
/// `1` (off by itself): where `native_input.dll` is among the mods that are on, our own keyboard and mouse stay off from the start. If it then does not work,
/// there is neither: so it stays off until somebody has played with it.
const CONTROLS: &str = "XIAOHU_NATIVE_MODS_CONTROLS";
/// `1` (off by itself: not run in the game yet): of a pack added while it is on, a library that others of the pack import comes in with those, and lies beside a
/// plugin of VISE's that imports it. Whatever did not come in that way is loaded by itself, as without this.
const HELPERS: &str = "XIAOHU_NATIVE_MODS_HELPERS";
/// Limits for copying a mod's companion data folder on `Add mod...`.
const MAX_COMPANION_FILES: usize = 512;
const MAX_COMPANION_BYTES: u64 = 64 << 20;
/// The two switches in the menu's own file.
pub(crate) const PLAIN_ROW: &str = "mods";
pub(crate) const VISE_ROW: &str = "vise";

/// What a mod that is off has behind its name. (The launcher's page for Classic does the same.)
const OFF: &str = ".off";
/// Beside the player's settings while mods are loaded: which ones.
pub(crate) const RUNNING: &str = "mods-running.txt";
/// The library is VISE's own, by any of these: it is never loaded as a plain mod.
const VISES: [&str; 2] = ["xinput1_4.dll", "vise_core.dll"];
/// What may come along with a library of the same name.
const COMPANIONS: [&str; 6] = ["ini", "json", "toml", "cfg", "xml", "txt"];
/// A larger one is not searched for what it offers.
const LARGEST: u64 = 256 << 20;
/// Maximum size of a `.luau` script accepted (matches VISE's 1 MiB ceiling).
const MAX_SCRIPT_BYTES: u64 = 1 << 20;

fn variable(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|text| !text.trim().is_empty())
}

// ---- The switches ------------------------------------------------------------------------------------------------------------------------

/// What the menu's own file says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Kept {
    pub(crate) plain: bool,
    pub(crate) vise: bool,
}

/// How a switch stands, and the variable that says so where the menu cannot change it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Switch {
    pub(crate) on: bool,
    pub(crate) fixed: Option<&'static str>,
}

/// "Load mods" off in the launcher goes before all; then the kind's own variable, of which only a clear yes is one; then what is kept.
fn switch(own: &'static str, kept: bool, variable: impl Fn(&str) -> Option<String>) -> Switch {
    if let Some(none) = NO_MODS.into_iter().find(|name| variable(name).is_some_and(|text| is_on(&text))) {
        return Switch { on: false, fixed: Some(none) };
    }
    match variable(own) {
        Some(text) => Switch { on: is_on(&text), fixed: Some(own) },
        None => Switch { on: kept, fixed: None },
    }
}

pub(crate) fn plain_switch(kept: Kept) -> Switch {
    switch(PLAIN, kept.plain, variable)
}

pub(crate) fn vise_switch(kept: Kept) -> Switch {
    switch(vise::WANTED, kept.vise, variable)
}

/// What becomes of the file `enabled`, VISE's switch in 4.1.2, and only of that: the player's answer, or nothing where nobody has to be asked, because
/// something else decides (`now`), they have used the switch here already (`said`), or there is no such file (`mark`, looked for last).
fn from_before(now: Switch, said: bool, mark: impl FnOnce() -> bool, asks: impl FnOnce() -> bool) -> Option<bool> {
    (now.fixed.is_none() && !said && mark()).then(asks)
}

// ---- What is there -----------------------------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Plain,
    /// VISE loads it, at the start alone.
    Plugin,
    /// A VISE Luau script (`VISE\scripts\*.luau`).
    Script,
    /// A multi-part mod pack (scripts, plugins, textures), managed as one entry.
    Pack,
}

/// A mod in its folder.
#[derive(Clone, Debug)]
pub(crate) struct Entry {
    /// The file's name as it is while the mod is on.
    pub(crate) id: String,
    pub(crate) path: PathBuf,
    pub(crate) kind: Kind,
    /// It is loaded at the next start, if its switch is on.
    pub(crate) on: bool,
    /// It is in this process.
    pub(crate) loaded: bool,
}

impl Entry {
    /// VISE's own part and no mod: it can be switched off, and stays where it is.
    pub(crate) fn is_vises_own(&self) -> bool {
        self.kind == Kind::Plugin && self.id.to_ascii_lowercase().starts_with("vise-")
    }
}

/// Why something with a mod did not go.
#[derive(Debug)]
pub(crate) enum Why {
    /// Unsupported file type or bad name.
    Name,
    /// Nothing is there, or a link to somewhere else.
    Gone,
    NoLibrary,
    /// Empty, oversized, binary, or non-UTF-8 `.luau` script.
    BadScript,
    /// `.cmd` and `.bat` files are never run.
    Batch,
    /// No supported mod files were found in a folder or zip.
    EmptyPack,
    /// Zip archive is damaged, encrypted, zip64, or unsafe.
    BadZip,
    /// There are several packs in it side by side, with these names.
    Several(String),
    /// Not enough free disk space (needs pack size plus 2 GiB free).
    NoSpace,
    /// Background pack operation stopped before finishing; rolled back cleanly.
    Cancelled,
    /// It is VISE's, and only VISE's folder is the place for it.
    Vises,
    ViseOff,
    PlainOff,
    /// A file of that name is there already.
    Taken,
    Windows(std::io::Error),
}

impl Why {
    /// In the menu's language.
    pub(crate) fn said(&self) -> String {
        let key = match self {
            Why::Name => "look.mods.why.name",
            Why::Gone => "look.mods.why.gone",
            Why::NoLibrary => "look.mods.why.no_library",
            Why::BadScript => "look.mods.why.bad_script",
            Why::Batch => "look.mods.why.batch",
            Why::EmptyPack => "look.mods.why.empty_pack",
            Why::BadZip => "look.mods.why.bad_zip",
            Why::NoSpace => "look.mods.why.no_space",
            Why::Cancelled => "look.mods.why.cancelled",
            Why::Vises => "look.mods.why.vises",
            Why::ViseOff => "look.mods.why.vise_off",
            Why::PlainOff => "look.mods.why.plain_off",
            Why::Taken => "look.mods.why.taken",
            Why::Several(names) => return i18n::format("look.mods.why.several", &[names]),
            Why::Windows(why) => return i18n::format("look.mods.why.windows", &[why]),
        };
        i18n::text(key).to_owned()
    }

    /// For the log.
    fn in_english(&self) -> String {
        i18n::in_english(|| self.said())
    }
}

impl From<std::io::Error> for Why {
    fn from(why: std::io::Error) -> Why {
        // ERROR_HANDLE_DISK_FULL (39) and ERROR_DISK_FULL (112) on Windows.
        if matches!(why.raw_os_error(), Some(39 | 112)) {
            Why::NoSpace
        } else {
            Why::Windows(why)
        }
    }
}

/// `mods` beside the program.
pub(crate) fn folder() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.join("mods"))
}

/// Where VISE has its plugins.
pub(crate) fn plugins() -> Option<PathBuf> {
    Some(vise::folder().ok()?.join("plugins"))
}

/// Where VISE has its Luau scripts.
pub(crate) fn scripts() -> Option<PathBuf> {
    Some(vise::folder().ok()?.join("scripts"))
}

/// A folder itself, and no link to one elsewhere.
fn is_a_folder(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|about| about.file_type().is_dir())
}

/// A file's name as a mod's, and whether that is on. Nothing for any other file.
fn named(name: &str) -> Option<(&str, bool)> {
    let is_mod = |name: &str| {
        let name = name.to_ascii_lowercase();
        [".dll", ".asi", ".luau"].iter().any(|end| name.len() > end.len() && name.ends_with(end))
    };
    if is_mod(name) {
        return Some((name, true));
    }
    let end = name.len().checked_sub(OFF.len())?;
    let (id, off) = (name.get(..end)?, name.get(end..)?);
    (off.eq_ignore_ascii_case(OFF) && is_mod(id)).then_some((id, false))
}

/// What is in a folder of mods, by name. Only that folder's own files: neither what lies deeper nor what a link leads to.
pub(crate) fn list(folder: &Path, kind: Kind) -> Vec<Entry> {
    if kind == Kind::Pack || !is_a_folder(folder) {
        return Vec::new();
    }
    let Ok(files) = std::fs::read_dir(folder) else { return Vec::new() };
    let loaded = here().plain.clone();
    let luau_loaded = kind == Kind::Script && vise_runs() && plugins().is_some_and(|p| is_loaded(&p.join("vise-luau.asi")));
    let mut all: Vec<Entry> = files
        .flatten()
        .filter_map(|file| {
            let name = file.file_name().into_string().ok()?;
            // (VISE plugins take `.asi`; VISE scripts take `.luau`; plain mods take `.dll`/`.asi`.)
            let (id, on) = named(&name).filter(|(id, _)| {
                let lower = id.to_ascii_lowercase();
                match kind {
                    Kind::Plain => lower.ends_with(".dll") || lower.ends_with(".asi"),
                    Kind::Plugin => lower.ends_with(".asi"),
                    Kind::Script => lower.ends_with(".luau"),
                    Kind::Pack => false,
                }
            })?;
            let path = folder.join(&name);
            let loaded = match kind {
                Kind::Plain => loaded.iter().any(|there| there.eq_ignore_ascii_case(id)),
                Kind::Plugin => is_loaded(&folder.join(id)),
                Kind::Script => luau_loaded && on,
                Kind::Pack => false,
            };
            is_a_file(&path).then(|| Entry { id: id.to_owned(), path, kind, on, loaded })
        })
        .collect();
    all.sort_by_cached_key(|entry| (entry.id.to_lowercase(), !entry.on));
    // (Of one that is there both on and off, the one that is on counts.)
    all.dedup_by(|later, first| later.id.to_lowercase() == first.id.to_lowercase());
    all
}

/// Lists all installed packs and loose mods for the active switches, hiding loose files that
/// belong to a pack so each multi-part mod appears as ONE entry.
pub(crate) fn list_all(plain: Option<&Path>, vise: Option<&Path>) -> Vec<Entry> {
    pack::cleanup_unfinished_once(plain, vise);
    let (mut all, owned) = pack::list(plain, vise);
    let keep_loose = |entry: &Entry| {
        let key = entry.path.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
        !owned.contains(&key)
    };
    if let Some(plain_dir) = plain {
        all.extend(list(plain_dir, Kind::Plain).into_iter().filter(keep_loose));
    }
    if let Some(vise_dir) = vise {
        all.extend(list(&vise_dir.join("plugins"), Kind::Plugin).into_iter().filter(keep_loose));
        all.extend(list(&vise_dir.join("scripts"), Kind::Script).into_iter().filter(keep_loose));
    }
    all
}

fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// Whether the library of this whole path is in the process.
fn is_loaded(path: &Path) -> bool {
    // SAFETY: a question with a path that ends in nought; nothing is kept of the answer.
    !unsafe { GetModuleHandleW(wide(path).as_ptr()) }.is_null()
}

/// A name out of a folder of others as it may stand in the log, a report and the menu: without what turns a line round or breaks it, and not endless.
pub(crate) fn shown(name: &str) -> String {
    const MOST: usize = 60;
    let harmless = |c: char| match c {
        '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}' => '_',
        c if c.is_control() => '_',
        c => c,
    };
    let mut out: String = name.chars().take(MOST).map(harmless).collect();
    if name.chars().nth(MOST).is_some() {
        out.push_str("...");
    }
    out
}

/// Clean stem for a mod file or pack name: letters, digits and a few signs, and none that Windows keeps for a device.
fn clean_stem(stem: &str) -> Option<String> {
    const LONGEST: usize = 64;
    let stem: String = stem.chars().map(|c| if c.is_alphanumeric() || " .-_()+".contains(c) { c } else { '_' }).take(LONGEST).collect();
    let stem = stem.trim_matches([' ', '.']);
    if stem.is_empty() {
        return None;
    }
    let first = stem.split('.').next().unwrap_or(stem).trim().to_ascii_uppercase();
    let numbered = |of: &str| first.strip_prefix(of).is_some_and(|rest| rest.chars().count() == 1 && rest.chars().all(char::is_numeric));
    let device = ["CON", "PRN", "AUX", "NUL"].contains(&&*first) || numbered("COM") || numbered("LPT");
    Some(format!("{}{stem}", if device { "_" } else { "" }))
}

/// The name a file gets in our folders: letters, digits and a few signs, and none that Windows keeps for a device.
fn clean(name: &str) -> Option<String> {
    let (stem, end) = name.rsplit_once('.')?;
    let end = end.to_ascii_lowercase();
    if !["dll", "asi", "luau"].contains(&&*end) {
        return None;
    }
    Some(format!("{}.{end}", clean_stem(stem)?))
}

fn is_batch_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".cmd") || lower.ends_with(".bat")
}

fn is_valid_script_bytes(bytes: &[u8]) -> bool {
    !bytes.is_empty() && bytes.len() as u64 <= MAX_SCRIPT_BYTES && std::str::from_utf8(bytes).is_ok() && !begins_like_a_library(bytes)
}

fn classify_library_bytes(lower_name: &str, bytes: &[u8]) -> Result<Kind, Why> {
    if VISES.iter().any(|own| lower_name.starts_with(own)) {
        return Err(Why::Vises);
    }
    if !begins_like_a_library(bytes) {
        return Err(Why::NoLibrary);
    }
    // (What a packer has made unreadable for us may still be one for Windows, which looks at it anew.)
    let info = ImageInfo::parse(bytes).unwrap_or_default();
    let offers = |begin: &str| info.exports.iter().filter_map(|export| export.name.as_deref()).any(|name| name.starts_with(begin));
    if offers("vise_core_") {
        return Err(Why::Vises);
    }
    Ok(if offers("vise_plugin_init") { Kind::Plugin } else { Kind::Plain })
}

// ---- What a file is ----------------------------------------------------------------------------------------------------------------------

/// Whether a file begins like a library for 64-bit Windows.
fn begins_like_a_library(bytes: &[u8]) -> bool {
    const AMD64: u16 = 0x8664;
    const DLL: u16 = 0x2000;
    let word = |at: usize| Some(u16::from_le_bytes(bytes.get(at..at.checked_add(2)?)?.try_into().ok()?));
    let whole = || {
        let at = u32::from_le_bytes(bytes.get(0x3c..0x40)?.try_into().ok()?) as usize;
        let header = bytes.get(at..at.checked_add(24)?)?;
        Some(bytes.starts_with(b"MZ") && header.starts_with(b"PE\0\0") && word(at + 4)? == AMD64 && word(at + 22)? & DLL != 0)
    };
    whole().unwrap_or(false)
}

/// Whose a library or script is, by its name and what it offers. The file is read as data: nothing of it runs.
fn whose(path: &Path) -> Result<Kind, Why> {
    let about = std::fs::symlink_metadata(path)?;
    if !about.file_type().is_file() {
        return Err(Why::Gone);
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
    if is_batch_name(&name) {
        return Err(Why::Batch);
    }
    if VISES.iter().any(|own| name.starts_with(own)) {
        return Err(Why::Vises);
    }
    if name.ends_with(".luau") {
        if about.len() == 0 || about.len() > MAX_SCRIPT_BYTES {
            return Err(Why::BadScript);
        }
        let bytes = std::fs::read(path)?;
        if !is_valid_script_bytes(&bytes) {
            return Err(Why::BadScript);
        }
        return Ok(Kind::Script);
    }
    if about.len() > LARGEST {
        return Ok(Kind::Plain);
    }
    let bytes = std::fs::read(path)?;
    classify_library_bytes(&name, &bytes)
}

// ---- Loading -----------------------------------------------------------------------------------------------------------------------------

/// What of others is in this process.
struct Here {
    /// Ran at the start.
    began: Kept,
    vise: Option<&'static str>,
    /// What the player has answered at this start about VISE's switch of 4.1.2.
    before: Option<bool>,
    plain: Vec<String>,
    /// So many textures of the game's are a mod's (`crate::system::mod_textures`).
    textures: usize,
    /// The one that is just being loaded.
    beginning: Option<String>,
    /// They ran, and Windows took them out again because they failed.
    failed: Vec<String>,
    /// Where it is noted for the next start.
    mark: Option<PathBuf>,
}

static HERE: Mutex<Here> = Mutex::new(Here { began: Kept { plain: false, vise: false }, vise: None, before: None, plain: Vec::new(), textures: 0, beginning: None, failed: Vec::new(), mark: None });
static ACTIVE: AtomicBool = AtomicBool::new(false);
static LOADED_PATHS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Whether plain mods or VISE are active in this start (switched on at start, or a mod was loaded live).
pub(crate) fn any_active() -> bool {
    ACTIVE.load(Relaxed)
}

/// Full paths of plain mods loaded by [`load`] in this process.
pub(crate) fn loaded_paths() -> Vec<PathBuf> {
    LOADED_PATHS.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Whether the code at `place` ([`xiaohu_native_loader::locate`]) is that of a plain mod loaded here. (What a mod has changed in the game's own code, and what it or
/// VISE has brought in by themselves, looks like somebody else's.)
pub(crate) fn is_in_one(place: &str) -> bool {
    is_one_of(place, &loaded_paths())
}

fn is_one_of(place: &str, mods: &[PathBuf]) -> bool {
    place.rsplit_once('+').is_some_and(|(name, _)| mods.iter().any(|file| file.file_name().is_some_and(|file| file.eq_ignore_ascii_case(name))))
}

#[cfg(test)]
#[test]
fn a_mods_own_code_is_told_from_the_games() {
    let mods = [r"D:\Game\mods\Trainer.asi", r"D:\Game\mods\a+b.dll"].map(PathBuf::from);
    assert!(["trainer.asi+0x1c40", "a+b.dll+0x10"].iter().all(|place| is_one_of(place, &mods)));
    assert!(["game.exe+0x1c40", "nvwgf2umx.dll+0x10", "0x7ff612340000", "Trainer.asi"].iter().all(|place| !is_one_of(place, &mods)));
}

fn here() -> MutexGuard<'static, Here> {
    HERE.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Here {
    fn names(&self) -> Option<String> {
        let beginning = self.beginning.as_ref().map(|name| format!("{} (it was just beginning)", shown(name)));
        let failed = self.failed.iter().map(|name| format!("{} (it failed while it was loaded)", shown(name)));
        let textures = (self.textures != 0).then(|| format!("textures ({})", self.textures));
        let all: Vec<String> = self.vise.map(str::to_owned).into_iter().chain(self.plain.iter().map(|name| shown(name))).chain(textures).chain(failed).chain(beginning).collect();
        (!all.is_empty()).then(|| all.join(", "))
    }

    /// Has the reports of crashes and the next start know of it.
    fn tell(&self) {
        let names = self.names();
        match (&self.mark, &names) {
            (Some(mark), Some(names)) => {
                if let Err(why) = std::fs::write(mark, names) {
                    tracing::warn!("mods: what is loaded could not be noted for the next start: {why}");
                }
            }
            // (The only one did not come in after all.)
            (Some(mark), None) => _ = std::fs::remove_file(mark),
            (None, _) => {}
        }
        // (The report is written while the process breaks down, so it gets words that stay. A few for every mod.)
        note_loaded_mods(names.map(|names| &*names.leak()));
    }
}

/// What VISE is at just now, for a crash.
pub(crate) fn vise_is(what: Option<&'static str>) {
    let mut here = here();
    here.vise = what;
    here.tell();
}

/// Whether the switches were on when the game began.
pub(crate) fn began() -> Kept {
    here().began
}

/// What the player has answered at this start about VISE's switch of 4.1.2; nothing where they were not asked.
pub(crate) fn before() -> Option<bool> {
    here().before
}

/// Whether VISE is in this process and has begun. (Where it did not begin, what it is at says so.)
pub(crate) fn vise_runs() -> bool {
    here().vise == Some("VISE")
}

/// Whether something of a library had run when Windows refused it: what it hooked before that may still lead into it. (Windows catches a crash of the first
/// thing a library does, and says "invalid access to memory", 998, or "its start failed", 1114.)
pub(crate) fn has_run(why: &std::io::Error) -> bool {
    matches!(why.raw_os_error(), Some(998 | 1114))
}

/// Loads a library of others by its whole path. What it asks for itself is looked for beside it and in Windows' folder, nowhere else, and Windows opens
/// no window over one that is broken. All libraries of others come in by this.
pub(crate) fn library(path: &Path) -> std::io::Result<HMODULE> {
    let path = wide(path);
    let mut before = 0;
    // SAFETY: this thread's own mode, put back below; and a whole path that ends in nought.
    let (module, why) = unsafe {
        let changed = SetThreadErrorMode(SEM_FAILCRITICALERRORS, &mut before) != 0;
        let module = LoadLibraryExW(path.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32);
        let why = std::io::Error::last_os_error();
        if changed {
            SetThreadErrorMode(before, std::ptr::null_mut());
        }
        (module, why)
    };
    if module.is_null() { Err(why) } else { Ok(module) }
}

/// Loads a plain mod, for as long as the game runs. (With no lock held: what the library does first may take as long as it likes.)
pub(crate) fn load(entry: &Entry) -> Result<(), Why> {
    if entry.kind != Kind::Plain {
        return Err(Why::Vises);
    }
    if !entry.on || !is_a_file(&entry.path) {
        return Err(Why::Gone);
    }
    if whose(&entry.path)? != Kind::Plain {
        return Err(Why::Vises);
    }
    {
        let mut here = here();
        if here.plain.iter().any(|there| there.eq_ignore_ascii_case(&entry.id)) {
            return Ok(());
        }
        // (One at a time, or a crash would be put down to the other. 170: "in use", in the words of Windows.)
        if here.beginning.is_some() {
            return Err(std::io::Error::from_raw_os_error(170).into());
        }
        // (Before it is loaded: if it crashes in there, the report is to name it.)
        here.failed.retain(|there| !there.eq_ignore_ascii_case(&entry.id));
        here.beginning = Some(entry.id.clone());
        here.tell();
    }
    // (One may be loaded while the game runs, at a start without mods. Does nothing if it was done.)
    crate::system::file_reads::before_mods();
    let began = Instant::now();
    let loaded = library(&entry.path);
    mod_cost::loading(began.elapsed());
    crate::system::file_reads::look_again();
    let mut here = here();
    here.beginning = None;
    match &loaded {
        Ok(_) => {
            ACTIVE.store(true, Relaxed);
            LOADED_PATHS.lock().unwrap_or_else(PoisonError::into_inner).push(entry.path.clone());
            here.plain.push(entry.id.clone());
        }
        Err(why) if has_run(why) => here.failed.push(entry.id.clone()),
        Err(_) => {}
    }
    here.tell();
    loaded?;
    Ok(())
}

fn helpers_on() -> bool {
    variable(HELPERS).is_some_and(|text| is_on(&text))
}

fn smart_order_on() -> bool {
    variable(SMART_ORDER).is_none_or(|text| is_on(&text))
}

/// The order they are loaded in: `.dll` before `.asi`, each by name. (A library that loads `.asi` files itself gets those that are here already: Windows has
/// each file once, and begins it once. So none is left out, and none is lost where that library fails or looks in another folder.)
fn order_for_load(mut all: Vec<Entry>) -> Vec<Entry> {
    all.sort_by_cached_key(|entry| {
        let name = entry.id.to_lowercase();
        (name.ends_with(".asi"), name)
    });
    all
}

/// Whether a plain keyboard/mouse replacement mod (`native_input.dll`) is enabled in `mods/` and will load
/// cleanly (no pending bad-end prompt), so built-in input hooks should stay off before `mods::start`.
pub(crate) fn will_bring_controls(program: &Path, data: &Path) -> bool {
    if variable(CONTROLS).is_none_or(|text| !is_on(&text)) || data.join(RUNNING).exists() {
        return false;
    }
    let kept = crate::panels::mods_kept(&data.join("settings.ini"));
    if !plain_switch(kept).on {
        return false;
    }
    if std::env::var("NATIVE_INPUT").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off")) {
        return false;
    }
    list(&program.join("mods"), Kind::Plain)
        .iter()
        .any(|entry| entry.on && entry.id.eq_ignore_ascii_case("native_input.dll") && matches!(whose(&entry.path), Ok(Kind::Plain)))
}

/// Loads those that are on, in their order. One that fails keeps none of the others.
fn load_each(all: &[Entry], mut load: impl FnMut(&Entry) -> Result<(), Why>) -> (Vec<String>, Vec<(String, String)>) {
    let (mut there, mut not) = (Vec::new(), Vec::new());
    for entry in all.iter().filter(|entry| entry.on) {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| load(entry))) {
            Ok(Ok(())) => there.push(shown(&entry.id)),
            Ok(Err(why)) => not.push((shown(&entry.id), why.in_english())),
            Err(_) => not.push((shown(&entry.id), "something of ours failed (it stands above)".into())),
        }
    }
    (there, not)
}

/// The mods that were loaded when the game last ended badly; nothing after a good end. It is asked once.
fn ended_badly_with(data: &Path) -> Option<String> {
    let mark = data.join(RUNNING);
    let names = std::fs::read(&mark).ok()?;
    if let Err(why) = std::fs::remove_file(&mark) {
        tracing::warn!("mods: the note of the last start stays: {why}");
    }
    let names = String::from_utf8_lossy(&names);
    let names: Vec<String> = names.split(", ").take(20).map(shown).filter(|name| !name.trim().is_empty()).collect();
    (!names.is_empty()).then(|| names.join(", "))
}

/// Asks the player before the game begins. `usually`: whether Yes is the button that Enter presses.
pub(crate) fn says_yes(text: &str, usually: bool) -> bool {
    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (text, name) = (wide(text), wide(crate::panels::brand::NAME));
    let button = if usually { 0 } else { MB_DEFBUTTON2 };
    // SAFETY: texts that end in nought.
    unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), name.as_ptr(), MB_YESNO | MB_ICONQUESTION | MB_TOPMOST | MB_SETFOREGROUND | button) == IDYES }
}

/// Loads what the player has switched on. Everything of ours is in place, and nothing of the game has run. Whatever fails here, the game starts.
/// `data`: the folder with the player's settings.
pub(crate) fn start(program: &Path, data: &Path, game: &Path, base: usize, image: &ImageInfo) {
    let report = match std::panic::catch_unwind(|| begin(program, data, game, base, image)) {
        Ok(report) => Some(report),
        Err(_) => {
            tracing::warn!("mods: something of ours failed (it stands above). The game goes on with what is loaded by now");
            None
        }
    };
    // (Who changes what the game reads is asked for from here on. Nothing without mods. The second: whether Native brings textures itself; then no mod does.)
    crate::system::mods_are_in(vise::brings_textures(), crate::system::mod_textures::come());
    // (Only words for the log: whatever fails in them, the game starts.)
    if let Some(report) = report.filter(|r| r.active)
        && std::panic::catch_unwind(|| report_start(&report)).is_err()
    {
        tracing::warn!("mods: the list of this start's mods could not be told");
    }
}

/// VISE, then the plain mods.
fn begin(program: &Path, data: &Path, game: &Path, base: usize, image: &ImageInfo) -> StartReport {
    let settings = data.join("settings.ini");
    let mut kept = crate::panels::mods_kept(&settings);
    let asks = || says_yes(&format!("{}\n\n{}", i18n::text("look.mods.vise.before"), i18n::text("look.mods.ask.about")), false);
    if let Some(yes) = from_before(vise_switch(kept), crate::panels::vise_is_said(&settings), || vise::has_the_old_mark(program), asks) {
        tracing::info!("mods: the file `enabled` in VISE's folder switched it on until 4.1.2; asked about it, the player says {}. F1 > Mods > Load VISE has that from now on", if yes { "yes" } else { "no" });
        crate::panels::keep_vise(yes);
        here().before = Some(yes);
        kept.vise = yes;
    }
    let (plain, vise) = (plain_switch(kept), vise_switch(kept));
    // (Read at every start, or it would be asked weeks later about a start long gone. Nothing is asked where no mod is to come in.)
    if let Some(names) = ended_badly_with(data) {
        tracing::info!("mods: the game did not end well the last time, with these: {names}");
        if (plain.on || vise.on) && says_yes(&i18n::format("look.mods.last_time", &[&names]), true) {
            tracing::info!("mods: off for this start, as the player wants it");
            here().mark = Some(data.join(RUNNING));
            return StartReport::default();
        }
    }
    {
        let mut here = here();
        here.mark = Some(data.join(RUNNING));
        here.began = Kept { plain: plain.on, vise: vise.on };
        ACTIVE.store(plain.on || vise.on, Relaxed);
    }
    if plain.on || vise.on {
        let plain_dir = plain.on.then(|| program.join("mods"));
        let vise_dir = vise.on.then(|| vise::folder().ok()).flatten();
        pack::cleanup_unfinished_once(plain_dir.as_deref(), vise_dir.as_deref());
    }
    // (What a mod asks of us: only where plain mods may come in. The title's code stays as it is for everybody else.)
    if plain.on {
        crate::mod_api::install(base, image);
    }
    // (Behind that: what is left of a broken install is no texture of a mod's.)
    textures(program, game, plain.on, vise.on);
    // (Also where it is off: it says so where somebody has asked for it and something else forbids it.)
    let began = Instant::now();
    // (Before anything of others is there, to see afterwards what they have changed.)
    if plain.on || vise.on {
        crate::system::mods_come();
    }
    let mut report = StartReport { active: plain.on || vise.on, plain_on: plain.on, vise_on: vise.on, ..StartReport::default() };
    report.vise_err = vise::start(program, game, base, image, kept.vise);
    if vise_runs() {
        mod_cost::loading(began.elapsed());
    }
    if !plain.on {
        if let Some(by) = plain.fixed.filter(|_| kept.plain) {
            tracing::info!("mods: off (plain mods skipped, by {by})");
        }
        return report;
    }
    let folder = program.join("mods");
    let listed = list(&folder, Kind::Plain);
    report.plain_listed = listed.iter().map(|entry| (entry.id.clone(), entry.on)).collect();
    let listed = if smart_order_on() { order_for_load(listed) } else { listed };
    let along = if helpers_on() { pack::brought_along(&folder) } else { HashSet::new() };
    let (along, mods): (Vec<Entry>, Vec<Entry>) = listed.into_iter().partition(|entry| entry.on && along.contains(&entry.id.to_lowercase()));
    let (mut there, mut not) = load_each(&mods, load);
    if !along.is_empty() {
        // (By the name alone: one that came in from beside a plugin of VISE's is not begun a second time from here.)
        let (came, left): (Vec<Entry>, Vec<Entry>) = along.into_iter().partition(|entry| is_loaded(Path::new(&entry.id)));
        for entry in came {
            tracing::info!("mods: {} came in with those that ask for it", shown(&entry.id));
            report.plain_loaded.insert(shown(&entry.id));
            // (Code in it is a mod's, too.)
            if is_loaded(&entry.path) {
                LOADED_PATHS.lock().unwrap_or_else(PoisonError::into_inner).push(entry.path);
            }
        }
        // (Whoever asks for these did not come in, or is off: they are loaded as they always were.)
        let more = load_each(&left, load);
        there.extend(more.0);
        not.extend(more.1);
    }
    for (name, why) in &not {
        tracing::warn!("mods: {name} did not load: {why}. The game goes on without it");
    }
    tracing::info!("mods: plain mods loaded: {}{}", there.len(), if there.is_empty() { String::new() } else { format!(" ({})", there.join(", ")) });
    report.plain_loaded.extend(there);
    report.plain_failed = not;
    report
}

/// Outcome of one installed mod at start, for the log summary.
#[derive(Clone, Debug, PartialEq, Eq)]
enum StartState {
    Loaded,
    NotLoaded(String),
    SwitchedOff,
    HandedToVise,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StartMod {
    name: String,
    state: StartState,
}

#[derive(Default)]
struct StartReport {
    active: bool,
    plain_on: bool,
    vise_on: bool,
    vise_err: Option<String>,
    plain_listed: Vec<(String, bool)>,
    plain_loaded: HashSet<String>,
    plain_failed: Vec<(String, String)>,
}

/// A failure reason as it may stand in one log line: no control or BiDi marks, and bounded length.
fn clean_reason(text: &str) -> String {
    const MOST: usize = 160;
    let harmless = |c: char| match c {
        '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}' => '_',
        c if c.is_control() => ' ',
        c => c,
    };
    let cleaned: String = text.chars().map(harmless).collect();
    let trimmed = cleaned.trim();
    let mut out: String = trimmed.chars().take(MOST).collect();
    if trimmed.chars().nth(MOST).is_some() {
        out.push_str("...");
    }
    out
}

/// Fixed-form log lines for a start's mods: one header line, then one line per mod. Of a kind whose switch is off none is named, for its folder is not
/// looked into; the header says which (`plain`, `vise`). The launcher may read these lines: a new form needs new words there.
fn start_lines(items: &[StartMod], plain: bool, vise: bool) -> Vec<String> {
    let mut lines = Vec::with_capacity(items.len() + 1);
    let word = |on: bool| if on { "on" } else { "off" };
    lines.push(format!("mods: this start: {} installed; plain mods {}, VISE {}", items.len(), word(plain), word(vise)));
    for item in items {
        let name = shown(&item.name);
        let line = match &item.state {
            StartState::Loaded => format!("mod: {name}: loaded"),
            StartState::NotLoaded(why) => format!("mod: {name}: not loaded: {}", clean_reason(why)),
            StartState::SwitchedOff => format!("mod: {name}: switched off"),
            StartState::HandedToVise => format!("mod: {name}: handed to VISE, which does not say"),
        };
        lines.push(line);
    }
    lines
}

/// Packages in `VISE\packages` by directory name alone, without opening any file inside them.
fn vise_packages(folder: &Path) -> Vec<(String, bool)> {
    if !is_a_folder(folder) {
        return Vec::new();
    }
    let Ok(items) = std::fs::read_dir(folder) else { return Vec::new() };
    let mut all: Vec<(String, bool)> = items
        .flatten()
        .filter_map(|item| {
            let name = item.file_name().into_string().ok()?;
            if !is_a_folder(&item.path()) {
                return None;
            }
            let lower = name.to_ascii_lowercase();
            if lower.starts_with("removed-") || lower == ".packs" {
                return None;
            }
            if let Some(end) = name.len().checked_sub(OFF.len()).filter(|&end| end > 0 && name.get(end..).is_some_and(|rest| rest.eq_ignore_ascii_case(OFF))) {
                return Some((name[..end].to_owned(), false));
            }
            if let Some(rest) = name.strip_prefix('.') {
                return (!rest.is_empty()).then(|| (rest.to_owned(), false));
            }
            Some((name, true))
        })
        .collect();
    all.sort_by_cached_key(|(name, on)| (name.to_lowercase(), !on));
    all.dedup_by(|later, first| later.0.to_lowercase() == first.0.to_lowercase());
    all
}

/// Logs one fixed-form line for every installed mod in the active folders once loading is through.
fn report_start(report: &StartReport) {
    let mut items = Vec::new();
    if report.plain_on {
        for (id, on) in &report.plain_listed {
            let key = shown(id);
            let state = if !*on {
                StartState::SwitchedOff
            } else if let Some((_, why)) = report.plain_failed.iter().find(|(failed, _)| failed == &key) {
                StartState::NotLoaded(why.clone())
            } else if report.plain_loaded.contains(&key) {
                StartState::Loaded
            } else {
                StartState::NotLoaded("did not load".into())
            };
            items.push(StartMod { name: id.clone(), state });
        }
    }
    if report.vise_on
        && let Ok(vise_dir) = vise::folder()
    {
        let vise_ok = vise_runs();
        let vise_why = || match &report.vise_err {
            Some(why) => format!("VISE did not load: {why}"),
            None => "VISE did not load".into(),
        };
        for entry in list(&vise_dir.join("plugins"), Kind::Plugin) {
            let state = if !entry.on {
                StartState::SwitchedOff
            } else if !vise_ok {
                StartState::NotLoaded(vise_why())
            } else if entry.loaded {
                StartState::Loaded
            } else {
                StartState::HandedToVise
            };
            items.push(StartMod { name: entry.id, state });
        }
        for entry in list(&vise_dir.join("scripts"), Kind::Script) {
            let state = if !entry.on {
                StartState::SwitchedOff
            } else if !vise_ok {
                StartState::NotLoaded(vise_why())
            } else {
                StartState::HandedToVise
            };
            items.push(StartMod { name: entry.id, state });
        }
        for (name, on) in vise_packages(&vise_dir.join("packages")) {
            let state = if !on {
                StartState::SwitchedOff
            } else if !vise_ok {
                StartState::NotLoaded(vise_why())
            } else {
                StartState::HandedToVise
            };
            items.push(StartMod { name, state });
        }
    }
    // (None that fits and none that does not: there are no textures of mods.)
    if let Some(found) = crate::system::mod_textures::found().filter(|found| found.replaced + found.not > 0) {
        let state = if found.replaced > 0 {
            StartState::Loaded
        } else {
            StartState::NotLoaded(format!("{} files did not fit", found.not))
        };
        items.push(StartMod { name: "textures".into(), state });
    } else {
        match vise::textures_are() {
            vise::Textures::Come => items.push(StartMod { name: "textures".into(), state: StartState::HandedToVise }),
            vise::Textures::Old => items.push(StartMod { name: "textures".into(), state: StartState::NotLoaded("vise-textures.asi is older than VISE 1.0".into()) }),
            vise::Textures::None => {}
        }
    }
    for line in start_lines(&items, report.plain_on, report.vise_on) {
        tracing::info!("{line}");
    }
}

/// Has the textures of mods stand in place of the game's: from `mods` and the folders in it while plain mods are on, from `mods\textures` in VISE's folder
/// while VISE is, and then from its packages, too, as far as its plugin does not bring those. Before any mod is loaded: VISE has that plugin for the same
/// files, and whoever lets it in has to know whether it is done already.
fn textures(program: &Path, game: &Path, plain: bool, vise: bool) {
    let begins = || {
        let root = vise.then(|| vise::folder().ok()).flatten();
        let of_vise = root.as_ref().map(|folder| folder.join("mods").join("textures"));
        let folders: Vec<PathBuf> = of_vise.into_iter().chain(plain.then(|| program.join("mods"))).collect();
        let wanted = variable(PACKAGES).is_none_or(|text| is_on(&text));
        let mut packages = root.as_deref().filter(|_| wanted).map(vise::packages::textures).unwrap_or_default();
        // (Whoever switched that plugin off wants what it brings gone, and not brought by somebody else.)
        if !packages.is_empty() && root.as_deref().is_some_and(vise::textures_are_off) {
            tracing::info!("mods: the textures in VISE's packages stay out, for its plugin for textures is switched off (F1 > Mods)");
            packages.clear();
        }
        let theirs = !packages.is_empty() && root.as_deref().is_some_and(vise::has_a_plugin_for_textures);
        crate::system::mod_textures::begin(&folders, &packages, theirs, game)
    };
    let Ok(textures @ 1..) = std::panic::catch_unwind(begins) else { return };
    let mut here = here();
    here.textures = textures;
    here.tell();
}

/// The process ends with this code. After a good end the next start asks nothing.
pub(crate) fn ended(code: u32) {
    pack::cancel_background_jobs();
    const BY_THE_CONSOLE: u32 = 0xC000_013A;
    if ![0, BY_THE_CONSOLE].contains(&code) {
        return;
    }
    // (Nobody is waited for here: at worst the next start asks once for nothing.)
    if let Ok(here) = HERE.try_lock()
        && here.names().is_some()
        && let Some(mark) = &here.mark
    {
        let _ = std::fs::remove_file(mark);
    }
}

// ---- What the menu does with them --------------------------------------------------------------------------------------------------------

/// A folder of ours to put something in.
fn made(folder: &Path) -> Result<(), Why> {
    std::fs::create_dir_all(folder)?;
    if is_a_folder(folder) { Ok(()) } else { Err(Why::Gone) }
}

/// The files beside `library` with its name and an ending of a settings' file. (Not where another library of that name has them too.)
fn companions(library: &Path, id: &str) -> Vec<PathBuf> {
    let (Some(folder), Some(stem)) = (library.parent(), Path::new(id).file_stem().and_then(|stem| stem.to_str())) else { return Vec::new() };
    COMPANIONS.iter().map(|end| folder.join(format!("{stem}.{end}"))).filter(|path| is_a_file(path)).collect()
}

/// What came of adding a mod.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Added {
    pub(crate) name: String,
    pub(crate) kind: Kind,
    /// A settings' file of that name was there already and has stayed as it was.
    pub(crate) kept: bool,
    /// Files of a pack that were there already in another version, which stayed: the pack was made for its own.
    pub(crate) others: Vec<String>,
    /// Whether this mod requires VISE (plugins, scripts, or a pack containing them).
    pub(crate) needs_vise: bool,
    /// Number of `.cmd` / `.bat` files left out (never run).
    pub(crate) skipped_batch: usize,
}

/// Whether a folder and all in it is small enough to be copied: counted before anything is, so none arrives in half.
fn is_small(folder: &Path, files: &mut usize, bytes: &mut u64) -> bool {
    std::fs::read_dir(folder).is_ok_and(|all| {
        all.flatten().all(|item| {
            let Ok(about) = std::fs::symlink_metadata(item.path()) else { return true };
            *files += 1;
            *bytes = bytes.saturating_add(if about.is_file() { about.len() } else { 0 });
            *files <= MAX_COMPANION_FILES && *bytes <= MAX_COMPANION_BYTES && (!about.file_type().is_dir() || is_small(&item.path(), files, bytes))
        })
    })
}

/// Copies a companion data folder (`from`) into `to` without overwriting existing files, skipping symlinks
/// and enforcing file-count and total-byte bounds. Returns whether any existing file was preserved.
fn copy_companion_dir(from: &Path, to: &Path, files: &mut usize, bytes: &mut u64) -> Result<bool, Why> {
    if !is_a_folder(from) {
        return Ok(false);
    }
    made(to)?;
    let mut kept = false;
    for item in std::fs::read_dir(from)?.flatten() {
        let src = item.path();
        let Ok(meta) = std::fs::symlink_metadata(&src) else { continue };
        if meta.file_type().is_symlink() {
            continue;
        }
        let dst = to.join(item.file_name());
        if meta.file_type().is_dir() {
            kept |= copy_companion_dir(&src, &dst, files, bytes)?;
        } else if meta.file_type().is_file() {
            if is_batch_name(&item.file_name().to_string_lossy()) {
                continue;
            }
            if *files >= MAX_COMPANION_FILES || bytes.saturating_add(meta.len()) > MAX_COMPANION_BYTES {
                break;
            }
            *files += 1;
            *bytes = bytes.saturating_add(meta.len());
            match std::fs::symlink_metadata(&dst) {
                Ok(_) => kept = true,
                Err(_) => whole(&src, &dst)?,
            }
        }
    }
    Ok(kept)
}

pub(crate) fn set_pack_job_in_flight(active: bool) {
    pack::set_job_in_flight(active);
}

pub(crate) fn take_cleaned_pack_note() -> Option<String> {
    pack::take_cleaned_note()
}

/// Copies a library, VISE script, `.zip` archive, or unpacked mod folder the player has chosen into the folder(s) for its kind.
/// Nothing that is already there is written over, and `.cmd`/`.bat` files are never run or copied.
pub(crate) fn add(source: &Path, plain: Option<&Path>, plugins: Option<&Path>, scripts: Option<&Path>) -> Result<Added, Why> {
    add_with_progress(source, plain, plugins, scripts, None)
}

/// Same as [`add`], reporting file-by-file progress and respecting cancellation for mod packs.
pub(crate) fn add_with_progress(
    source: &Path,
    plain: Option<&Path>,
    plugins: Option<&Path>,
    scripts: Option<&Path>,
    progress: Option<&PackProgress>,
) -> Result<Added, Why> {
    let meta = std::fs::symlink_metadata(source)?;
    if meta.file_type().is_symlink() {
        return Err(Why::Gone);
    }
    let vise_root = plugins.and_then(Path::parent).or_else(|| scripts.and_then(Path::parent));
    if meta.file_type().is_dir() {
        return pack::add_dir(source, plain, vise_root, progress);
    }
    let raw_name = source.file_name().and_then(|name| name.to_str()).ok_or(Why::Name)?;
    if is_batch_name(raw_name) {
        return Err(Why::Batch);
    }
    if raw_name.to_ascii_lowercase().ends_with(".zip") {
        return pack::add_zip(source, plain, vise_root, progress);
    }
    let mut name = clean(raw_name).ok_or(Why::Name)?;
    let kind = whose(source)?;
    // (VISE takes no other ending.)
    if kind == Kind::Plugin
        && let Some(stem) = name.strip_suffix(".dll")
    {
        name = format!("{stem}.asi");
    }
    let folder = match kind {
        Kind::Plain => plain.ok_or(Why::PlainOff)?,
        Kind::Plugin => plugins.ok_or(Why::ViseOff)?,
        Kind::Script => scripts.ok_or(Why::ViseOff)?,
        Kind::Pack => return Err(Why::Name),
    };
    made(folder)?;
    let to = folder.join(&name);
    if list(folder, kind).iter().any(|there| there.id.to_lowercase() == name.to_lowercase()) || std::fs::symlink_metadata(&to).is_ok() {
        return Err(Why::Taken);
    }
    let mut kept = false;
    for from in companions(source, &source.file_name().unwrap_or_default().to_string_lossy()) {
        let to = to.with_extension(from.extension().unwrap_or_default());
        match std::fs::symlink_metadata(&to) {
            Ok(_) => kept = true,
            Err(_) => whole(&from, &to)?,
        }
    }
    if smart_order_on()
        && let (Some(src_dir), Some(src_stem), Some(dst_stem)) = (
            source.parent(),
            source.file_stem().and_then(|s| s.to_str()),
            Path::new(&name).file_stem().and_then(|s| s.to_str()),
        )
    {
        let companion_dir = src_dir.join(src_stem);
        // (Not a folder that has ours in it: a copy into itself has no end.)
        let has_ours = || match (std::fs::canonicalize(&companion_dir), std::fs::canonicalize(folder)) {
            (Ok(theirs), Ok(ours)) => ours.starts_with(theirs),
            _ => true,
        };
        if is_a_folder(&companion_dir) && !has_ours() {
            if is_small(&companion_dir, &mut 0, &mut 0) {
                kept |= copy_companion_dir(&companion_dir, &folder.join(dst_stem), &mut 0, &mut 0)?;
            } else {
                tracing::warn!("mods: the folder beside {} is too large to be copied (over {MAX_COMPANION_FILES} files or {} MiB): put it into the folder of mods by hand", shown(&name), MAX_COMPANION_BYTES >> 20);
            }
        }
    }
    whole(source, &to)?;
    let label = match kind {
        Kind::Plain => "a plain mod",
        Kind::Plugin => "a plugin of VISE's",
        Kind::Script => "a script of VISE's",
        Kind::Pack => "a mod pack",
    };
    tracing::info!("mods: added {} ({label})", shown(&name));
    Ok(Added { name, kind, kept, others: Vec::new(), needs_vise: matches!(kind, Kind::Plugin | Kind::Script), skipped_batch: 0 })
}

/// Copies a file whole or not at all.
fn whole(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut new = to.as_os_str().to_owned();
    new.push(".new");
    let new = PathBuf::from(new);
    let done = std::fs::copy(from, &new).and_then(|_| std::fs::rename(&new, to));
    if done.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    done
}

/// Switches a mod on or off for the next start, by its name and in its own folder.
pub(crate) fn set_on(entry: &Entry, on: bool) -> Result<(), Why> {
    set_on_with_progress(entry, on, None)
}

/// Same as [`set_on`], reporting per-file progress and respecting cancellation for mod packs.
pub(crate) fn set_on_with_progress(entry: &Entry, on: bool, progress: Option<&PackProgress>) -> Result<(), Why> {
    if entry.kind == Kind::Pack {
        return pack::set_on(entry, on, folder().as_deref(), vise::folder().ok().as_deref(), progress);
    }
    if entry.on == on {
        return Ok(());
    }
    if !is_a_file(&entry.path) {
        return Err(Why::Gone);
    }
    let to = entry.path.with_file_name(if on { entry.id.clone() } else { format!("{}{OFF}", entry.id) });
    if std::fs::symlink_metadata(&to).is_ok() {
        return Err(Why::Taken);
    }
    std::fs::rename(&entry.path, &to)?;
    tracing::info!("mods: {} is {} from the next start on", shown(&entry.id), if on { "on" } else { "off" });
    Ok(())
}

/// Moves a mod and its settings' files into `removed-<date>` in its folder. Nothing is deleted. The name of that folder.
pub(crate) fn remove(entry: &Entry, date: &str) -> Result<String, Why> {
    remove_with_progress(entry, date, None)
}

/// Same as [`remove`], reporting per-file progress and respecting cancellation for mod packs.
pub(crate) fn remove_with_progress(entry: &Entry, date: &str, progress: Option<&PackProgress>) -> Result<String, Why> {
    if entry.kind == Kind::Pack {
        return pack::remove(entry, date, folder().as_deref(), vise::folder().ok().as_deref(), progress);
    }
    let from = entry.path.parent().ok_or(Why::Gone)?;
    if !is_a_file(&entry.path) {
        return Err(Why::Gone);
    }
    let name = format!("removed-{date}");
    let to = from.join(&name);
    made(&to)?;
    let stem = |id: &str| Path::new(id).file_stem().map(|stem| stem.to_string_lossy().to_lowercase());
    let shared = list(from, entry.kind).iter().any(|other| !other.id.eq_ignore_ascii_case(&entry.id) && stem(&other.id) == stem(&entry.id));
    std::fs::rename(&entry.path, free(&to, &entry.id)?)?;
    for file in if shared { Vec::new() } else { companions(&entry.path, &entry.id) } {
        let moved = free(&to, &file.file_name().unwrap_or_default().to_string_lossy()).and_then(|to| Ok(std::fs::rename(&file, to)?));
        if let Err(why) = moved {
            tracing::warn!("mods: a settings' file of {} stays: {}", shown(&entry.id), why.in_english());
        }
    }
    tracing::info!("mods: {} is in {name} now", shown(&entry.id));
    Ok(name)
}

/// A path in `folder` where nothing is yet: `name`, else with a number.
fn free(folder: &Path, name: &str) -> Result<PathBuf, Why> {
    let (stem, end) = name.rsplit_once('.').unwrap_or((name, ""));
    let numbered = (2..1000).map(|n| format!("{stem} ({n}).{end}"));
    std::iter::once(name.to_owned()).chain(numbered).map(|name| folder.join(name)).find(|path| std::fs::symlink_metadata(path).is_err()).ok_or(Why::Taken)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of its own for a test, which goes with it.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Folder {
            let path = std::env::temp_dir().join(format!("xiaohu-native-mods-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Folder(path)
        }

        fn put(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let path = self.0.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, bytes).unwrap();
            path
        }

        fn has(&self, name: &str) -> bool {
            self.0.join(name).is_file()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn with(set: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let set: Vec<(String, String)> = set.iter().map(|(name, value)| (name.to_string(), value.to_string())).collect();
        move |name| set.iter().find(|(there, _)| there == name).map(|(_, value)| value.clone())
    }

    fn ids(all: &[Entry]) -> Vec<(&str, bool)> {
        all.iter().map(|entry| (&*entry.id, entry.on)).collect()
    }

    /// A library that every Windows has, and that does nothing by being there.
    fn library_of_windows() -> Vec<u8> {
        std::fs::read(r"C:\Windows\System32\version.dll").unwrap()
    }

    #[test]
    fn off_by_itself_and_what_the_launcher_forbids_stays_off() {
        let of = |kept, set: &[(&str, &str)]| switch(PLAIN, kept, with(set));
        assert_eq!(of(false, &[]), Switch { on: false, fixed: None });
        assert_eq!(of(true, &[]), Switch { on: true, fixed: None });
        for (word, on) in [("1", true), ("on", true), ("0", false), ("off", false), ("no", false), ("perhaps", false)] {
            for kept in [false, true] {
                assert_eq!(of(kept, &[(PLAIN, word)]), Switch { on, fixed: Some(PLAIN) }, "{word}");
            }
        }
        for name in NO_MODS {
            assert_eq!(of(true, &[(PLAIN, "1"), (name, "1")]), Switch { on: false, fixed: Some(name) }, "{name}");
            assert!(of(true, &[(name, "0")]).on, "{name}");
        }
    }

    #[test]
    fn vises_switch_of_before_is_asked_about_and_only_where_nothing_else_decides() {
        let of = |fixed, said, mark, yes| {
            let (looked, asked) = (std::cell::Cell::new(false), std::cell::Cell::new(false));
            let see = |cell: &std::cell::Cell<bool>, is: bool| {
                cell.set(true);
                is
            };
            let answer = from_before(Switch { on: false, fixed }, said, || see(&looked, mark), || see(&asked, yes));
            (answer, looked.get(), asked.get())
        };
        // There is the file: the player's word counts, and nothing without it.
        assert_eq!(of(None, false, true, true), (Some(true), true, true));
        assert_eq!(of(None, false, true, false), (Some(false), true, true));
        assert_eq!(of(None, false, false, true), (None, true, false));
        // Whoever has used the switch here, or has a variable for it, is not asked, and the folder is not looked at.
        assert_eq!(of(None, true, true, true), (None, false, false));
        assert_eq!(of(Some(NO_MODS[0]), false, true, true), (None, false, false));
    }

    #[test]
    fn a_folder_of_mods_is_listed_by_name_and_only_with_its_own_files() {
        let folder = Folder::new("list");
        assert!(list(&folder.0.join("nowhere"), Kind::Plain).is_empty());
        for name in ["b.dll", "A.asi", "c.DLL.off", "b.dll.off", "readme.txt", ".enabled", ".dll", "x.dll.new", "deeper/d.dll", "removed-2026-12-29/e.dll"] {
            folder.put(name, b"x");
        }
        std::fs::create_dir(folder.0.join("folder.dll")).unwrap();
        assert_eq!(ids(&list(&folder.0, Kind::Plain)), [("A.asi", true), ("b.dll", true), ("c.DLL", false)]);
    }

    #[test]
    fn a_link_leads_nowhere() {
        let folder = Folder::new("link");
        let real = folder.put("elsewhere/real.dll", b"x");
        std::fs::create_dir(folder.0.join("mods")).unwrap();
        // (Windows lets not everybody make one; where it does not, there is nothing to try.)
        if std::os::windows::fs::symlink_file(&real, folder.0.join("mods/link.dll")).is_ok() {
            assert!(list(&folder.0.join("mods"), Kind::Plain).is_empty());
        }
        if std::os::windows::fs::symlink_dir(folder.0.join("elsewhere"), folder.0.join("other")).is_ok() {
            assert!(list(&folder.0.join("other"), Kind::Plain).is_empty() && made(&folder.0.join("other")).is_err());
        }
    }

    #[test]
    fn they_come_in_their_order_and_one_that_fails_keeps_none_away() {
        let folder = Folder::new("order");
        for name in ["c.dll", "a.asi", "B.dll", "d.dll.off", "e.dll"] {
            folder.put(name, b"x");
        }
        let mut asked = Vec::new();
        let (there, not) = load_each(&list(&folder.0, Kind::Plain), |entry| {
            asked.push(entry.id.clone());
            match &*entry.id {
                "B.dll" => Err(Why::NoLibrary),
                "c.dll" => panic!("a test's"),
                _ => Ok(()),
            }
        });
        assert_eq!(asked, ["a.asi", "B.dll", "c.dll", "e.dll"]);
        assert_eq!(there, ["a.asi", "e.dll"]);
        assert_eq!(not.iter().map(|(name, _)| &**name).collect::<Vec<_>>(), ["B.dll", "c.dll"]);
    }

    #[test]
    fn a_broken_file_and_vises_own_are_refused_before_windows_sees_them() {
        let folder = Folder::new("broken");
        let whole = library_of_windows();
        let mut small = whole.clone();
        let at = u32::from_le_bytes(small[0x3c..0x40].try_into().unwrap()) as usize;
        small[at + 4..at + 6].copy_from_slice(&0x14cu16.to_le_bytes());
        for (name, bytes) in [("text.dll", b"no library".as_slice()), ("empty.dll", b"".as_slice()), ("cut.dll", &whole[..0x40]), ("for-32-bit.dll", small.as_slice())] {
            assert!(matches!(whose(&folder.put(name, bytes)), Err(Why::NoLibrary)), "{name}");
        }
        assert_eq!(whose(&folder.put("good.asi", &whole)).unwrap(), Kind::Plain);
        for name in ["xinput1_4.dll", "XInput1_4.dll", "vise_core.dll"] {
            assert!(matches!(whose(&folder.put(name, &whole)), Err(Why::Vises)), "{name}");
        }
        for entry in list(&folder.0, Kind::Plain).iter().filter(|entry| entry.id != "good.asi") {
            assert!(load(entry).is_err(), "{}", entry.id);
        }
        assert!(here().plain.is_empty() && here().beginning.is_none());
        // A plugin of VISE's is never loaded here, whatever it is.
        let plugin = Entry { kind: Kind::Plugin, ..list(&folder.0, Kind::Plain).into_iter().find(|entry| entry.id == "good.asi").unwrap() };
        assert!(matches!(load(&plugin), Err(Why::Vises)));
    }

    #[test]
    fn names_are_cleaned() {
        assert_eq!(clean("My Mod (2).DLL").as_deref(), Some("My Mod (2).dll"));
        assert_eq!(clean("Мод-1.asi").as_deref(), Some("Мод-1.asi"));
        assert_eq!(clean("a\u{202e}b;%PATH%&c.dll").as_deref(), Some("a_b__PATH__c.dll"));
        assert_eq!(clean(" ..x. .dll").as_deref(), Some("x.dll"));
        assert_eq!([clean("con.dll"), clean("COM1.x.asi"), clean("comet.dll")].map(Option::unwrap), ["_con.dll", "_COM1.x.asi", "comet.dll"]);
        for name in ["x.exe", "dll", ".dll", "...dll", "x.dll.off"] {
            assert_eq!(clean(name), None, "{name}");
        }
        assert!(clean(&format!("{}.dll", "x".repeat(500))).unwrap().len() < 80);
        assert_eq!(shown("a\nb\u{202e}c.dll"), "a_b_c.dll");
        assert!(shown(&"x".repeat(500)).len() < 70);
    }

    #[test]
    fn adding_writes_over_nothing_and_removing_deletes_nothing() {
        let folder = Folder::new("files");
        let (mods, plugins) = (folder.0.join("mods"), folder.0.join("VISE").join("plugins"));
        let source = folder.put("download/Car;Pack.dll", &library_of_windows());
        for (name, text) in [("Car;Pack.ini", "new"), ("Car;Pack.exe", "a program"), ("other.ini", "another's")] {
            folder.put(&format!("download/{name}"), text.as_bytes());
        }
        let date = "2026-12-29";
        // Its kind is switched off: nothing is even made.
        assert!(matches!(add(&source, None, Some(&plugins), None), Err(Why::PlainOff)) && !mods.exists() && !plugins.exists());
        // The player's own settings from before stay.
        folder.put("mods/Car_Pack.ini", b"mine");
        let added = add(&source, Some(&mods), Some(&plugins), None).unwrap();
        assert_eq!(added, Added { name: "Car_Pack.dll".into(), kind: Kind::Plain, kept: true, others: Vec::new(), needs_vise: false, skipped_batch: 0 });
        assert!(folder.has("mods/Car_Pack.dll") && !folder.has("mods/Car_Pack.exe") && !folder.has("mods/other.ini"));
        assert_eq!(std::fs::read(mods.join("Car_Pack.ini")).unwrap(), b"mine");
        assert!(matches!(add(&source, Some(&mods), None, None), Err(Why::Taken)));
        // Off and on, in its own folder.
        let only = || list(&mods, Kind::Plain).remove(0);
        set_on(&only(), false).unwrap();
        assert!(folder.has("mods/Car_Pack.dll.off") && !only().on && only().id == "Car_Pack.dll");
        assert!(matches!(add(&source, Some(&mods), None, None), Err(Why::Taken)), "also where it is off");
        // Removed while it is off, twice on one day: all of it is still there.
        assert_eq!(remove(&only(), date).unwrap(), "removed-2026-12-29");
        assert!(list(&mods, Kind::Plain).is_empty() && !folder.has("mods/Car_Pack.ini"));
        assert!(!add(&source, Some(&mods), None, None).unwrap().kept);
        remove(&only(), date).unwrap();
        for name in ["Car_Pack.dll", "Car_Pack.ini", "Car_Pack (2).dll", "Car_Pack (2).ini"] {
            assert!(folder.has(&format!("mods/removed-2026-12-29/{name}")), "{name}");
        }
    }

    #[test]
    fn a_plugin_is_switched_in_its_own_folder() {
        let folder = Folder::new("plugins");
        folder.put("VISE/plugins/Suit.asi", b"x");
        folder.put("VISE/plugins/Suit.ini", b"x");
        folder.put("VISE/plugins/vise-mnk.asi", b"x");
        folder.put("VISE/plugins/a-library-of-one.dll", b"x");
        let plugins = folder.0.join("VISE").join("plugins");
        let all = list(&plugins, Kind::Plugin);
        assert_eq!(ids(&all), [("Suit.asi", true), ("vise-mnk.asi", true)]);
        assert_eq!([all[0].is_vises_own(), all[1].is_vises_own()], [false, true]);
        for entry in &all {
            set_on(entry, false).unwrap();
        }
        assert!(folder.has("VISE/plugins/Suit.asi.off") && folder.has("VISE/plugins/vise-mnk.asi.off") && !folder.0.join("mods").exists());
        remove(&list(&plugins, Kind::Plugin)[0], "2026-12-29").unwrap();
        assert!(folder.has("VISE/plugins/removed-2026-12-29/Suit.asi") && folder.has("VISE/plugins/removed-2026-12-29/Suit.ini"));
    }

    #[test]
    fn luau_scripts_install_list_toggle_and_remove_in_vise_scripts() {
        let folder = Folder::new("vise_scripts");
        let scripts = folder.0.join("VISE").join("scripts");
        let source = folder.put("download/DriveHUD.luau", b"-- drive hud script\nreturn true\n");
        folder.put("download/DriveHUD.ini", b"[hud]\nscale=1\n");
        assert!(matches!(add(&source, None, None, None), Err(Why::ViseOff)));
        let added = add(&source, None, None, Some(&scripts)).unwrap();
        assert_eq!(added, Added { name: "DriveHUD.luau".into(), kind: Kind::Script, kept: false, others: Vec::new(), needs_vise: true, skipped_batch: 0 });
        let all = list(&scripts, Kind::Script);
        assert_eq!(ids(&all), [("DriveHUD.luau", true)]);
        set_on(&all[0], false).unwrap();
        assert!(folder.has("VISE/scripts/DriveHUD.luau.off"));
        assert_eq!(ids(&list(&scripts, Kind::Script)), [("DriveHUD.luau", false)]);
        remove(&list(&scripts, Kind::Script)[0], "2026-12-30").unwrap();
        assert!(list(&scripts, Kind::Script).is_empty());
        assert!(folder.has("VISE/scripts/removed-2026-12-30/DriveHUD.luau"));
        assert!(folder.has("VISE/scripts/removed-2026-12-30/DriveHUD.ini"));
        // Batch files and bad scripts are refused clearly.
        let batch = folder.put("download/Link textures.cmd", b"@echo off\n");
        assert!(matches!(add(&batch, Some(&folder.0.join("mods")), None, Some(&scripts)), Err(Why::Batch)));
        let empty = folder.put("download/Empty.luau", b"");
        assert!(matches!(add(&empty, None, None, Some(&scripts)), Err(Why::BadScript)));
    }

    #[test]
    fn a_bad_end_is_asked_about_once() {
        let folder = Folder::new("mark");
        assert_eq!(ended_badly_with(&folder.0), None);
        folder.put(RUNNING, "VISE, car.dll (it was just beginning)".as_bytes());
        assert_eq!(ended_badly_with(&folder.0).as_deref(), Some("VISE, car.dll (it was just beginning)"));
        assert_eq!(ended_badly_with(&folder.0), None);
        folder.put(RUNNING, b"");
        assert_eq!(ended_badly_with(&folder.0), None);
        // What a report and the question say of all that is loaded.
        let of = |vise, plain: &[&str], beginning: Option<&str>| Here { began: Kept::default(), vise, before: None, plain: plain.iter().map(|name| name.to_string()).collect(), textures: 0, beginning: beginning.map(str::to_owned), failed: Vec::new(), mark: None }.names();
        assert_eq!(of(None, &[], None), None);
        assert_eq!(of(Some("VISE"), &["a.dll"], Some("b.asi")).as_deref(), Some("VISE, a.dll, b.asi (it was just beginning)"));
        // One that ran and failed stays named; one that never ran does not.
        let failed = Here { began: Kept::default(), vise: None, before: None, plain: Vec::new(), textures: 0, beginning: None, failed: vec!["c.dll".into()], mark: None };
        assert_eq!(failed.names().as_deref(), Some("c.dll (it failed while it was loaded)"));
        // Textures alone are named, too: they may be why it ended.
        assert_eq!(Here { textures: 12, failed: Vec::new(), ..failed }.names().as_deref(), Some("textures (12)"));
        assert_eq!([998, 1114, 126, 193].map(|code| has_run(&std::io::Error::from_raw_os_error(code))), [true, true, false, false]);
    }

    #[test]
    fn libraries_come_before_what_leans_on_them_and_none_is_left_out() {
        let folder = Folder::new("smart-order");
        for name in ["alpha.asi", "beta.dll", "gamma.asi", "omega.dll", "off.dll.off"] {
            folder.put(name, b"x");
        }
        let all = order_for_load(list(&folder.0, Kind::Plain));
        assert_eq!(ids(&all), [("beta.dll", true), ("off.dll", false), ("omega.dll", true), ("alpha.asi", true), ("gamma.asi", true)]);
    }

    #[test]
    fn companion_folder_copies_without_overwriting_existing_files() {
        let folder = Folder::new("companion-dir");
        folder.put("src/Menu/settings.ini", b"default");
        folder.put("src/Menu/sub/data.txt", b"payload");
        folder.put("dst/Menu/settings.ini", b"player");
        let (mut files, mut bytes) = (0usize, 0u64);
        let kept = copy_companion_dir(&folder.0.join("src/Menu"), &folder.0.join("dst/Menu"), &mut files, &mut bytes).unwrap();
        assert!(kept);
        assert_eq!(files, 2);
        assert_eq!(std::fs::read(folder.0.join("dst/Menu/settings.ini")).unwrap(), b"player");
        assert_eq!(std::fs::read(folder.0.join("dst/Menu/sub/data.txt")).unwrap(), b"payload");
        let small = |files: usize| is_small(&folder.0.join("src/Menu"), &mut { files }, &mut 0);
        // (Two files and a folder.)
        assert_eq!([0, MAX_COMPANION_FILES - 3, MAX_COMPANION_FILES - 2].map(small), [true, true, false]);
    }

    #[test]
    fn start_lines_format_every_mod_outcome() {
        assert_eq!(start_lines(&[], true, false), vec!["mods: this start: 0 installed; plain mods on, VISE off"]);
        let items = [
            StartMod { name: "Trainer.asi".into(), state: StartState::Loaded },
            StartMod { name: "Broken.dll".into(), state: StartState::NotLoaded("not a library\nline2".into()) },
            StartMod { name: "Old.dll".into(), state: StartState::SwitchedOff },
            StartMod { name: "DriveHUD.luau".into(), state: StartState::HandedToVise },
            StartMod { name: "kziox-real".into(), state: StartState::HandedToVise },
            StartMod { name: "textures".into(), state: StartState::Loaded },
        ];
        assert_eq!(
            start_lines(&items, true, true),
            vec![
                "mods: this start: 6 installed; plain mods on, VISE on",
                "mod: Trainer.asi: loaded",
                "mod: Broken.dll: not loaded: not a library line2",
                "mod: Old.dll: switched off",
                "mod: DriveHUD.luau: handed to VISE, which does not say",
                "mod: kziox-real: handed to VISE, which does not say",
                "mod: textures: loaded",
            ]
        );
    }

    #[test]
    fn vise_packages_lists_active_and_switched_off_folders_only() {
        let folder = Folder::new("vise-packages");
        let pkgs = folder.0.join("packages");
        for dir in ["car", "car.off", "old.off", ".hidden", ".packs", "removed-2027-01-01", "\u{6c7d}\u{8f66}"] {
            std::fs::create_dir_all(pkgs.join(dir)).unwrap();
        }
        folder.put("packages/readme.txt", b"x");
        assert_eq!(
            vise_packages(&pkgs),
            vec![("car".into(), true), ("hidden".into(), false), ("old".into(), false), ("\u{6c7d}\u{8f66}".into(), true)]
        );
    }
}
