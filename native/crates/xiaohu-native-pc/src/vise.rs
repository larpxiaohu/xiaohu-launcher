//! VISE, the script extender by letilav0, where the player has it and asks for it (docs/VISE.md). Nothing of it is in this program or its package,
//! and nothing is fetched.
//!
//! It is off unless the player has switched it on in F1 > Mods or set `XIAOHU_NATIVE_VISE=1`. Nothing in its folder can switch it on: the file `enabled`,
//! which did in 4.1.2, only has the start ask, once ([`has_the_old_mark`]). This is the only way VISE comes in; what else belongs to mods is in
//! [`crate::mods`].
//! VISE knows the game's program by its size in memory, and ours is larger by two sections ([`crate::system::program`]), so it gets a profile of its
//! own beside the player's, which stay as they are. Then its library is loaded and told where the program is. That comes behind all of ours, on the
//! first thread, outside Windows' loader, before the game's first instruction. Whatever fails is said in the log, and the game goes on without it.
//!
//! By AryanPatelx (pull request 15), joined here with our own work for the same.
use std::ffi::c_void;
use std::ops::Range;
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::OnceLock;
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::Duration;

use windows_sys::Win32::Foundation::FreeLibrary;
use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
use xiaohu_native_pe::ImageInfo;

use crate::mods::vise_is;

pub(crate) mod packages;

/// `1`: VISE is wanted, `0`: it is not, whatever lies in its folder.
pub(crate) const WANTED: &str = "XIAOHU_NATIVE_VISE";
/// Its folder, whole and on a drive; else `VISE` beside the program.
const FOLDER: &str = "XIAOHU_NATIVE_VISE_DIR";
/// `0`: the game keeps its input while VISE's menu is open.
const INPUT: &str = "XIAOHU_NATIVE_VISE_INPUT";
/// The launcher's "Load mods" is off; the other two are Classic's names, for a start without the launcher.
pub(crate) const NO_MODS: [&str; 3] = ["XIAOHU_NATIVE_NO_MODS", "XIAOHU_NO_MODS", "VICTORY_NO_MODS"];
/// VISE's own switch.
const THEIR_OFF: &str = "VISE_DISABLE_BOOTSTRAP";
/// Where VISE looks for the game's archives.
const THEIR_GAME: &str = "VISE_GAME_DIR";

pub(crate) const CORE: &str = "vise_core.dll";
/// VISE's way into Classic. Here it would start VISE a second time.
const PROXY: &str = "xinput1_4.dll";
/// The plugin of VISE's own that brings textures, and where it looks for single ones in VISE's folder. (And in its [`packages`].)
const TEXTURES: &str = "vise-textures.asi";
const TEXTURES_LIE: &str = r"mods\textures";
/// It has this function from VISE 1.0 on. Those before took only a program exactly as large as the console's, and ours is larger.
const EARLY: &std::ffi::CStr = c"vise_plugin_start_early";
/// Profiles made here are called so, and never read as somebody's own.
const MADE: &str = "xiaohu-native-";
const SCHEMA: &str = "vise.profile.v1";
/// No profile is as large as that.
const LARGEST: u64 = 16 << 20;

/// VISE begins on the thread the game needs. If that takes longer than this, the log says who holds the start.
const LONG: Duration = Duration::from_secs(120);

const SET_IMAGE: &std::ffi::CStr = c"vise_core_set_game_image";
const BOOTSTRAP: &std::ffi::CStr = c"vise_core_bootstrap";
type SetImage = unsafe extern "C" fn(*const c_void, u64);
type Bootstrap = unsafe extern "C" fn(*const u16) -> i32;

pub(crate) fn is_on(text: &str) -> bool {
    matches!(text.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")
}

fn is_off(text: &str) -> bool {
    matches!(text.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
}

/// A file itself, and no link to one elsewhere.
pub(crate) fn is_a_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|about| about.file_type().is_file())
}

/// What the player asked for.
#[derive(Debug, PartialEq, Eq)]
enum Asked {
    Nothing,
    /// VISE, but no mods at all.
    NoMods,
    From(PathBuf),
}

/// Its folder: the one named, else that beside the program. (Never from wherever the program happens to be started, nor over the network.)
fn root(program: &Path, variable: impl Fn(&str) -> Option<String>) -> Result<PathBuf, String> {
    let on_a_drive = |path: &Path| {
        path.is_absolute() && matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
    };
    match variable(FOLDER).map(|text| PathBuf::from(text.trim())) {
        Some(named) if on_a_drive(&named) => Ok(named),
        Some(_) => Err(format!("{FOLDER} has to be a whole path on a drive of this PC")),
        None => Ok(program.join("VISE")),
    }
}

/// The same for this process.
pub(crate) fn folder() -> Result<PathBuf, String> {
    let program = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.to_owned())).ok_or("the program does not know where it is")?;
    root(&program, |name| std::env::var(name).ok().filter(|text| !text.trim().is_empty()))
}

/// Whether the file is there that switched VISE on in 4.1.2.
pub(crate) fn has_the_old_mark(program: &Path) -> bool {
    root(program, |name| std::env::var(name).ok().filter(|text| !text.trim().is_empty())).is_ok_and(|root| is_a_file(&root.join("enabled")))
}

/// `variable` tells what is set, nothing where it is empty; `kept`: the menu's switch, which counts where no variable says anything.
fn asked(program: &Path, kept: bool, variable: impl Fn(&str) -> Option<String>) -> Result<Asked, String> {
    let wanted = match variable(WANTED) {
        Some(text) if is_on(&text) => true,
        Some(text) if is_off(&text) => false,
        Some(_) => return Err(format!("{WANTED} is neither 1 nor 0")),
        None => kept,
    };
    if !wanted {
        return Ok(Asked::Nothing);
    }
    if NO_MODS.iter().any(|name| variable(name).is_some_and(|text| is_on(&text))) || variable(THEIR_OFF).is_some_and(|text| !is_off(&text)) {
        return Ok(Asked::NoMods);
    }
    root(program, variable).map(Asked::From)
}

/// Where VISE keeps its profiles: `profiles_dir` in its `vise.ini`, if that is a folder inside its own.
fn profiles(root: &Path) -> PathBuf {
    let text = std::fs::read_to_string(root.join("vise.ini")).unwrap_or_default();
    let named = text.lines().find_map(|line| {
        let (key, value) = line.split(['#', ';']).next()?.split_once('=')?;
        let value = value.trim().trim_matches(['"', '\'']).trim();
        (key.trim().eq_ignore_ascii_case("profiles_dir") && !value.is_empty()).then(|| PathBuf::from(value))
    });
    match named {
        Some(inside) if inside.components().all(|part| matches!(part, Component::Normal(_))) => root.join(inside),
        Some(_) => {
            tracing::warn!("mods: vise.ini names a folder of profiles outside VISE's own; the usual one is taken");
            root.join("profiles")
        }
        None => root.join("profiles"),
    }
}

fn blanks(bytes: &[u8], from: usize) -> usize {
    from + bytes[from..].iter().take_while(|byte| byte.is_ascii_whitespace()).count()
}

fn end_of_text(bytes: &[u8], from: usize) -> Option<usize> {
    let mut at = from + 1;
    loop {
        match bytes.get(at)? {
            b'"' => return Some(at + 1),
            b'\\' => at += 2,
            _ => at += 1,
        }
    }
}

fn end_of_value(bytes: &[u8], from: usize) -> Option<usize> {
    match bytes.get(from)? {
        b'"' => end_of_text(bytes, from),
        b'{' | b'[' => {
            let (mut depth, mut at) = (0usize, from);
            loop {
                match bytes.get(at)? {
                    b'"' => {
                        at = end_of_text(bytes, at)?;
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' if depth == 1 => return Some(at + 1),
                    b'}' | b']' => depth -= 1,
                    _ => {}
                }
                at += 1;
            }
        }
        _ => {
            let len = bytes[from..].iter().take_while(|byte| !matches!(byte, b',' | b'}' | b']') && !byte.is_ascii_whitespace()).count();
            (len > 0).then_some(from + len)
        }
    }
}

/// Where the value of `name` stands in a JSON text whose outermost value is an object. Only that object's own members count.
fn member(json: &str, name: &str) -> Option<Range<usize>> {
    let bytes = json.as_bytes();
    // (Some editors put a mark before the text.)
    let mut at = blanks(bytes, if json.starts_with('\u{feff}') { 3 } else { 0 });
    if bytes.get(at) != Some(&b'{') {
        return None;
    }
    at += 1;
    loop {
        at = blanks(bytes, at);
        match bytes.get(at)? {
            b',' => {
                at += 1;
                continue;
            }
            b'"' => {}
            _ => return None,
        }
        let key = at..end_of_text(bytes, at)?;
        at = blanks(bytes, key.end);
        if bytes.get(at) != Some(&b':') {
            return None;
        }
        let from = blanks(bytes, at + 1);
        let value = from..end_of_value(bytes, from)?;
        if json.get(key.start + 1..key.end - 1)? == name {
            return Some(value);
        }
        at = value.end;
    }
}

pub(crate) fn text<'a>(json: &'a str, name: &str) -> Option<&'a str> {
    json.get(member(json, name)?)?.strip_prefix('"')?.strip_suffix('"')
}

/// A number, as it is or in quotes, by tens or with `0x`.
fn number(json: &str, name: &str) -> Option<u32> {
    let said = json.get(member(json, name)?)?.trim_matches('"').trim();
    match said.strip_prefix("0x").or_else(|| said.strip_prefix("0X")) {
        Some(digits) => u32::from_str_radix(digits, 16).ok(),
        None => said.parse().ok(),
    }
}

/// `json` for the program `name` of `size` bytes in memory; all else in it stays to the letter.
fn made_ours(json: &str, name: &str, size: u32) -> Option<String> {
    let (program, bytes) = (member(json, "executable")?, member(json, "pe_image_size")?);
    // (In the form it had.)
    let bytes_said = if json[bytes.clone()].starts_with('"') { format!("\"0x{size:08X}\"") } else { size.to_string() };
    let mut out = json.to_owned();
    let mut edits = [(program, format!("\"{name}\"")), (bytes, bytes_said)];
    // (From behind, so that the first one's place is still right.)
    edits.sort_by_key(|(place, _)| std::cmp::Reverse(place.start));
    for (place, new) in edits {
        out.replace_range(place, &new);
    }
    Some(out)
}

/// The game's program: its name, when it was made, how large it was, and how large it is in memory now.
#[derive(Clone, Copy)]
struct Program<'a> {
    name: &'a str,
    timestamp: u32,
    original: u32,
    now: u32,
}

/// Sees to it that `folder` has a profile for the program as it is: one of the player's, or one made here from theirs. Its name.
fn profile(folder: &Path, program: Program) -> Result<String, String> {
    let entries = std::fs::read_dir(folder).map_err(|why| format!("its folder of profiles cannot be read: {why}"))?;
    let mut names: Vec<String> = entries.filter_map(|entry| entry.ok()?.file_name().into_string().ok()).collect();
    names.sort();
    let mut original = None;
    for name in names {
        let lower = name.to_ascii_lowercase();
        let path = folder.join(&name);
        if !lower.ends_with(".json")
            || [MADE, "natives."].iter().any(|begin| lower.starts_with(begin))
            || !std::fs::metadata(&path).is_ok_and(|about| about.is_file() && about.len() <= LARGEST)
        {
            continue;
        }
        let Ok(json) = std::fs::read_to_string(&path) else { continue };
        let is_one = text(&json, "schema") == Some(SCHEMA) && member(&json, "hooks").is_some_and(|hooks| json[hooks].starts_with('{'));
        if !is_one || number(&json, "coff_timestamp") != Some(program.timestamp) {
            continue;
        }
        match number(&json, "pe_image_size") {
            Some(size) if size == program.now => return Ok(name),
            Some(size) if size == program.original && original.is_none() => original = Some((name, json)),
            _ => {}
        }
    }
    let (from, json) = original.ok_or("it has no profile for this build of the game")?;
    let ours = made_ours(&json, program.name, program.now).ok_or_else(|| format!("its profile {from} is not understood"))?;
    let build: String = text(&json, "build").unwrap_or("game").chars().take(40).map(|c| if c.is_ascii_alphanumeric() || ".-_".contains(c) { c } else { '_' }).collect();
    let name = format!("{MADE}{build}.json");
    let path = folder.join(&name);
    if !is_a_file(&path) || !std::fs::read_to_string(&path).is_ok_and(|there| there == ours) {
        // (Whole or not at all; and a link of that name is replaced, not followed.)
        let new = folder.join(format!("{MADE}{build}.tmp"));
        std::fs::write(&new, ours).and_then(|()| std::fs::rename(&new, &path)).map_err(|why| format!("the profile {name} cannot be written: {why}"))?;
    }
    Ok(name)
}

/// Whether a file is a library with the two functions asked of VISE. Read as data: nothing of a wrong one ever runs.
fn is_vise(file: &Path) -> bool {
    let has = |info: &ImageInfo, name: &std::ffi::CStr| info.exports.iter().any(|export| export.name.as_deref().map(str::as_bytes) == Some(name.to_bytes()));
    let info = std::fs::read(file).ok().and_then(|bytes| ImageInfo::parse(&bytes).ok());
    info.is_some_and(|info| info.is_dll() && has(&info, SET_IMAGE) && has(&info, BOOTSTRAP))
}

/// Whether there is a file with a texture in this folder or `deeper` ones. (No links are followed, and a folder with a dot before its name is switched off.)
fn has_a_texture(folder: &Path, deeper: usize) -> bool {
    let Ok(files) = std::fs::read_dir(folder) else { return false };
    files.flatten().any(|file| {
        let Ok(kind) = file.file_type() else { return false };
        let name = file.file_name().to_string_lossy().to_ascii_lowercase();
        if kind.is_dir() { deeper > 0 && !name.starts_with('.') && has_a_texture(&file.path(), deeper - 1) } else { kind.is_file() && name.ends_with(".dgtex") }
    })
}

/// What VISE's plugin for textures will do with this program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Textures {
    /// It is not there, or has nothing to bring.
    None,
    /// It is too old for a program of this size.
    Old,
    Come,
}

fn textures(root: &Path) -> Textures {
    let plugin = root.join("plugins").join(TEXTURES);
    // (Of a package only what VISE itself takes: for a texture that lies elsewhere in one the plugin does nothing, and the game would wait for it in vain.)
    let some_lie = || has_a_texture(&root.join(TEXTURES_LIE), 8) || packages::found(root, |_, _| ()).iter().any(|folder| has_a_texture(folder, 8));
    if !is_a_file(&plugin) || !some_lie() {
        return Textures::None;
    }
    if is_new(&plugin) { Textures::Come } else { Textures::Old }
}

/// Whether this plugin for textures does something in a program as large as ours ([`EARLY`]).
fn is_new(plugin: &Path) -> bool {
    let info = std::fs::read(plugin).ok().and_then(|bytes| ImageInfo::parse(&bytes).ok());
    info.is_some_and(|info| info.exports.iter().any(|export| export.name.as_deref().map(str::as_bytes) == Some(EARLY.to_bytes())))
}

/// Whether VISE in this folder has a plugin for textures that does something here. Asked before VISE is loaded: it may still not begin. (By what it can do, and
/// not by its name: VISE begins every plugin early that has [`EARLY`], and of its own only the one for textures does. Somebody's may be called otherwise.)
pub(crate) fn has_a_plugin_for_textures(root: &Path) -> bool {
    let is_one = |path: &Path| path.extension().is_some_and(|end| end.eq_ignore_ascii_case("asi")) && is_a_file(path) && is_new(path);
    is_a_file(&root.join(CORE)) && std::fs::read_dir(root.join("plugins")).is_ok_and(|files| files.flatten().any(|file| is_one(&file.path())))
}

/// Whether the player has switched VISE's own plugin for textures off: F1 > Mods puts `.off` behind its name then.
pub(crate) fn textures_are_off(root: &Path) -> bool {
    let plugins = root.join("plugins");
    !is_a_file(&plugins.join(TEXTURES)) && is_a_file(&plugins.join(format!("{TEXTURES}.off")))
}

static TEXTURES_ARE: OnceLock<Textures> = OnceLock::new();

/// What VISE's plugin for textures does at this start ([`brings_textures`]).
pub(crate) fn textures_are() -> Textures {
    TEXTURES_ARE.get().copied().unwrap_or(Textures::None)
}

/// Whether VISE runs and brings textures, so that the game's first texture file waits for it. (It begins on a thread of its own.)
pub(crate) fn brings_textures() -> bool {
    if !crate::mods::vise_runs() {
        return false;
    }
    let textures = folder().map_or(Textures::None, |root| textures(&root));
    if textures == Textures::Old {
        tracing::warn!("mods: {TEXTURES} is older than VISE 1.0 and does nothing in this version of the game, which is larger than the console's: VISE 1.2.1 or newer brings one that does");
    }
    _ = TEXTURES_ARE.set(textures);
    textures == Textures::Come
}

/// Loads VISE and has it begin. What it brings itself (`plugins`, `scripts`) is VISE's own doing.
fn bootstrap(root: &Path, base: usize, size: u32) -> Result<(), String> {
    if !is_vise(&root.join(CORE)) {
        return Err(format!("{CORE} is not of a version known here"));
    }
    let wide = |path: &Path| path.as_os_str().encode_wide().chain([0]).collect::<Vec<u16>>();
    // (Before it is loaded: if it crashes in there, the report is to name it.)
    vise_is(Some("VISE (it was just beginning)"));
    let module = crate::mods::library(&root.join(CORE)).map_err(|why| {
        vise_is(crate::mods::has_run(&why).then_some("VISE (it did not begin)"));
        format!("{CORE}: {why}")
    })?;
    // SAFETY: the library just loaded, and names that end in nought.
    let found = unsafe { (GetProcAddress(module, SET_IMAGE.as_ptr().cast()), GetProcAddress(module, BOOTSTRAP.as_ptr().cast())) };
    let (Some(set_image), Some(bootstrap)) = found else {
        // SAFETY: nothing of it was called or kept.
        unsafe { FreeLibrary(module) };
        vise_is(None);
        return Err(format!("{CORE} has lost its functions while it was loaded"));
    };
    // SAFETY: the two functions as VISE's `core_runtime.h` declares them.
    let (set_image, bootstrap) = unsafe {
        (
            std::mem::transmute::<unsafe extern "system" fn() -> isize, SetImage>(set_image),
            std::mem::transmute::<unsafe extern "system" fn() -> isize, Bootstrap>(bootstrap),
        )
    };
    let root = wide(root);
    // SAFETY: the process's own program, which is there until the end, and a path that ends in nought. Nothing of the game runs yet.
    let began = unsafe {
        set_image(base as *const c_void, size.into());
        bootstrap(root.as_ptr())
    };
    if began != 1 {
        // (It stays loaded: nobody here knows what it has changed already.)
        vise_is(Some("VISE (it did not begin)"));
        return Err("it does not begin; its own log (vise.log) may say why".into());
    }
    Ok(())
}

/// Does `f`, and has another thread do `says` if that is not over after `long`.
fn said_if_long<T>(long: Duration, says: impl FnOnce() + Send + 'static, f: impl FnOnce() -> T) -> T {
    let (over, waits) = channel::<()>();
    let (there, begun) = channel::<()>();
    let other = std::thread::Builder::new().name("pc-mods".into()).spawn(move || {
        let _ = there.send(());
        if waits.recv_timeout(long) == Err(RecvTimeoutError::Timeout) {
            says();
        }
    });
    // (It has to be there first: no thread can begin while a library that hangs is being loaded.)
    if other.is_ok() {
        let _ = begun.recv_timeout(Duration::from_secs(1));
    }
    let came = f();
    drop(over);
    came
}

/// Whether VISE runs now.
fn begins(at: &Path, game: &Path, base: usize, image: &ImageInfo, kept: bool) -> Result<bool, String> {
    let variable = |name: &str| std::env::var(name).ok().filter(|text| !text.trim().is_empty());
    let root = match asked(at, kept, variable)? {
        Asked::Nothing => return Ok(false),
        Asked::NoMods => {
            tracing::info!("mods: off (VISE skipped)");
            return Ok(false);
        }
        Asked::From(root) => root,
    };
    if at.join(PROXY).exists() || root.join(PROXY).exists() {
        return Err(format!("a {PROXY} lies beside the program or in VISE's folder and would start it a second time; take it away there"));
    }
    if !is_a_file(&root.join(CORE)) {
        return Err(format!("there is no {CORE} in its folder"));
    }
    let own = std::env::current_exe().ok().and_then(|exe| Some(exe.file_name()?.to_str()?.to_owned()));
    let now = crate::scripthook::image_size(base) as u32;
    let program = Program { name: own.as_deref().unwrap_or("nxiaohu.exe"), timestamp: image.timestamp, original: image.size_of_image, now };
    let profile = profile(&profiles(&root), program)?;
    if variable(THEIR_GAME).is_none() {
        // SAFETY: on Windows this is one call of the system's, which any thread may make.
        unsafe { std::env::set_var(THEIR_GAME, game) };
    }
    // (In the words the launcher looks for once it gives up such a start.)
    let says = || tracing::error!("the game cannot start: VISE has not come back for {} s. Switch \"Load mods\" off in the launcher, then try again", LONG.as_secs());
    said_if_long(LONG, says, || bootstrap(&root, base, now))?;
    vise_is(Some("VISE"));
    // (Whoever finds the game deaf can take this away and keep the rest.)
    let holds = !variable(INPUT).is_some_and(|text| is_off(&text));
    xiaohu_native_input::set_vise_enabled(holds);
    tracing::info!("mods: VISE loaded, with the profile {profile}; its open menu {}", if holds { "has the input" } else { "leaves the game its input" });
    Ok(true)
}

/// Loads the player's VISE if they ask for it ([`crate::mods::start`]). Everything of ours is in place, and nothing of the game has run.
pub(crate) fn start(program: &Path, game: &Path, base: usize, image: &ImageInfo, kept: bool) -> Option<String> {
    let why = match std::panic::catch_unwind(|| begins(program, game, base, image, kept)) {
        Ok(Ok(_)) => return None,
        Ok(Err(why)) => why,
        Err(_) => "something of ours failed (it stands above)".into(),
    };
    tracing::warn!("mods: VISE did not load: {why}. The game goes on without it");
    Some(why)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGINAL: u32 = 0x0B06_D000;
    const NOW: u32 = 0x0B07_3000;
    const OURS: Program = Program { name: "nxiaohu.exe", timestamp: 0x6AF7_83D4, original: ORIGINAL, now: NOW };

    /// A folder of its own for a test, which goes with it.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Folder {
            let path = std::env::temp_dir().join(format!("xiaohu-native-vise-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(path.join("VISE").join("profiles")).unwrap();
            Folder(path)
        }

        fn vise(&self) -> PathBuf {
            self.0.join("VISE")
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn sample(size: &str, timestamp: &str) -> String {
        format!(
            "{{\n  \"schema\": \"vise.profile.v1\",\n  \"build\": \"1.0.2.1\",\n  \"note\": \"a }} and a \\\" in it\",\n  \"executable\": \"game_scarlett_master.exe\",\n  \"pe_image_size\": {size},\n  \"coff_timestamp\": \"{timestamp}\",\n  \"hooks\": {{\n    \"script_tick\": {{ \"rva\": \"0x03DE2550\", \"pe_image_size\": 1 }}\n  }}\n}}\n"
        )
    }

    fn with(set: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let set: Vec<(String, String)> = set.iter().map(|(name, value)| (name.to_string(), value.to_string())).collect();
        move |name| set.iter().find(|(there, _)| there == name).map(|(_, value)| value.clone())
    }

    #[test]
    fn nothing_is_loaded_unless_it_is_asked_for() {
        let folder = Folder::new("asked");
        let (at, vise) = (&folder.0, folder.vise());
        std::fs::write(vise.join(CORE), b"x").unwrap();
        assert_eq!(asked(at, false, with(&[])), Ok(Asked::Nothing), "VISE's files alone are no wish");
        std::fs::write(vise.join("enabled"), b"").unwrap();
        assert_eq!(asked(at, false, with(&[])), Ok(Asked::Nothing), "nor is any file that comes with them");
        assert_eq!(asked(at, true, with(&[])), Ok(Asked::From(vise.clone())), "the player's own switch");
        for off in ["0", "off", " No "] {
            assert_eq!(asked(at, true, with(&[(WANTED, off)])), Ok(Asked::Nothing), "{off}");
        }
        assert!(asked(at, true, with(&[(WANTED, "perhaps")])).is_err());
        for name in NO_MODS.into_iter().chain([THEIR_OFF]) {
            assert_eq!(asked(at, false, with(&[(WANTED, "1"), (name, "1")])), Ok(Asked::NoMods), "{name}");
            assert_eq!(asked(at, false, with(&[(WANTED, "1"), (name, "0")])), Ok(Asked::From(vise.clone())), "{name}");
        }
    }

    #[test]
    fn another_folder_is_a_whole_path_on_a_drive() {
        let at = Path::new(r"D:\Xiaohu\target\native\native");
        let from = |folder| asked(at, false, with(&[(WANTED, "1"), (FOLDER, folder)]));
        assert_eq!(from(r"E:\mods\VISE"), Ok(Asked::From(r"E:\mods\VISE".into())));
        for folder in ["VISE", r".\VISE", r"E:VISE", r"\VISE", r"\\server\share\VISE"] {
            assert!(from(folder).is_err(), "{folder}");
        }
    }

    #[test]
    fn the_folder_of_profiles_stays_inside() {
        let folder = Folder::new("ini");
        let root = folder.vise();
        assert_eq!(profiles(&root), root.join("profiles"));
        for (line, inside) in [("profiles_dir = mine ; a word", "mine"), ("Profiles_Dir=\"a\\b\"", "a\\b"), ("profiles_dir=..\\out", "profiles"), ("profiles_dir=C:\\out", "profiles")] {
            std::fs::write(root.join("vise.ini"), format!("[core]\n# profiles_dir=no\n{line}\n")).unwrap();
            assert_eq!(profiles(&root), root.join(inside), "{line}");
        }
    }

    #[test]
    fn a_profile_is_made_beside_the_players_and_theirs_stays() {
        let folder = Folder::new("profile");
        let profiles = folder.vise().join("profiles");
        let theirs = sample(&ORIGINAL.to_string(), "0x6AF783D4");
        std::fs::write(profiles.join("1.0.2.1.json"), &theirs).unwrap();
        std::fs::write(profiles.join("broken.json"), "{ not one").unwrap();
        for _ in 0..2 {
            assert_eq!(profile(&profiles, OURS).unwrap(), "xiaohu-native-1.0.2.1.json");
        }
        assert_eq!(std::fs::read_to_string(profiles.join("1.0.2.1.json")).unwrap(), theirs);
        let ours = std::fs::read_to_string(profiles.join("xiaohu-native-1.0.2.1.json")).unwrap();
        assert_eq!(ours, theirs.replace("game_scarlett_master.exe", "nxiaohu.exe").replace(&ORIGINAL.to_string(), &NOW.to_string()));
        assert_eq!(std::fs::read_dir(&profiles).unwrap().count(), 3, "nothing half written stays");
        // One of the player's that fits as it is goes first.
        std::fs::write(profiles.join("mine.json"), sample(&NOW.to_string(), "0x6AF783D4")).unwrap();
        assert_eq!(profile(&profiles, OURS).unwrap(), "mine.json");
    }

    #[test]
    fn a_profile_for_another_build_is_none() {
        let folder = Folder::new("other-build");
        let profiles = folder.vise().join("profiles");
        assert!(profile(&profiles, OURS).is_err());
        std::fs::write(profiles.join("a.json"), sample(&ORIGINAL.to_string(), "0x11111111")).unwrap();
        std::fs::write(profiles.join("b.json"), sample("12345", "0x6AF783D4")).unwrap();
        assert!(profile(&profiles, OURS).is_err());
        assert!(profile(&profiles.join("not-there"), OURS).is_err());
    }

    #[test]
    fn a_profile_is_read_by_its_outermost_members() {
        let json = format!("\u{feff}{}", sample("\"0x0B06D000\"", "0x6AF783D4"));
        assert_eq!((text(&json, "schema"), number(&json, "pe_image_size"), number(&json, "coff_timestamp")), (Some(SCHEMA), Some(ORIGINAL), Some(0x6AF7_83D4)));
        assert_eq!(number(&made_ours(&json, "nxiaohu.exe", NOW).unwrap(), "pe_image_size"), Some(NOW));
        assert!(made_ours(&json, "nxiaohu.exe", NOW).unwrap().contains("\"0x0B073000\""), "in the form it had");
        assert_eq!(member(&json, "rva"), None);
        for broken in ["", "[]", "{", "{\"a\"", "{\"a\":", "{\"a\":\"", "{\"a\\", "{\"a\":[1,{\"b\":2}", "nothing"] {
            assert_eq!(member(broken, "z"), None, "{broken}");
        }
    }

    #[test]
    fn textures_are_waited_for_only_where_there_are_some() {
        let folder = Folder::new("textures");
        let root = folder.vise();
        let deep = root.join(r"mods\textures\ground");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::create_dir_all(root.join("plugins")).unwrap();
        std::fs::copy(r"C:\Windows\System32\version.dll", root.join("plugins").join(TEXTURES)).unwrap();
        assert_eq!(textures(&root), Textures::None, "the plugin alone");
        std::fs::create_dir_all(root.join(r"mods\textures\.disabled")).unwrap();
        std::fs::write(root.join(r"mods\textures\.disabled\a.dgtex"), b"x").unwrap();
        assert_eq!(textures(&root), Textures::None, "one that is switched off");
        let package = root.join(r"packages\car");
        std::fs::create_dir_all(package.join("textures")).unwrap();
        std::fs::create_dir_all(package.join("choose")).unwrap();
        std::fs::write(package.join(r"choose\a.dgtex"), b"x").unwrap();
        std::fs::write(package.join("vise.mod.json"), r#"{ "schema": "vise.mod.v1", "id": "car" }"#).unwrap();
        assert_eq!(textures(&root), Textures::None, "a package's that lies where VISE does not look");
        std::fs::write(package.join(r"textures\a.dgtex"), b"x").unwrap();
        assert_eq!(textures(&root), Textures::Old, "a package's");
        std::fs::remove_file(package.join("vise.mod.json")).unwrap();
        assert_eq!(textures(&root), Textures::None, "a folder that is no package");
        std::fs::write(deep.join("A.DGTEX"), b"x").unwrap();
        assert_eq!(textures(&root), Textures::Old, "a library without the function the newer ones have");
        std::fs::write(root.join(CORE), b"x").unwrap();
        assert!(!has_a_plugin_for_textures(&root), "nor does that one bring what is in packages");
        assert!(!textures_are_off(&root));
        let off = root.join("plugins").join(format!("{TEXTURES}.off"));
        std::fs::rename(root.join("plugins").join(TEXTURES), &off).unwrap();
        assert!(textures_are_off(&root), "switched off in F1");
        assert_eq!(textures(&root), Textures::None, "textures alone");
        std::fs::remove_file(off).unwrap();
        assert!(!textures_are_off(&root), "one that is not there at all is not switched off");
    }

    #[test]
    fn who_holds_the_start_is_named_and_nobody_else() {
        let (tells, told) = channel();
        let quick = tells.clone();
        assert_eq!(said_if_long(Duration::from_secs(60), move || quick.send("quick").unwrap(), || 7), 7);
        // (This one comes back once it has been named.)
        let named = said_if_long(Duration::from_millis(20), move || tells.send("long").unwrap(), || told.recv_timeout(Duration::from_secs(20)));
        assert_eq!(named, Ok("long"));
    }

    #[test]
    fn a_library_that_is_not_there_or_is_another_is_refused() {
        let folder = Folder::new("library");
        let root = folder.vise();
        assert!(bootstrap(&root, 0, 0).is_err(), "none");
        std::fs::write(root.join(CORE), b"no library").unwrap();
        assert!(bootstrap(&root, 0, 0).is_err(), "no library at all, and Windows is not asked about it");
        std::fs::copy(r"C:\Windows\System32\version.dll", root.join(CORE)).unwrap();
        assert!(bootstrap(&root, 0, 0).unwrap_err().contains("not of a version known"), "one without VISE's functions");
    }
}
