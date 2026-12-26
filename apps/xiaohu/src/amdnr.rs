//! AMDNR (docs/frame-generation.md), an OptiScaler for AMD Radeon cards, with a
//! copy of the player's own (`XIAOHU_AMDNR`, alias `VICTORY_AMDNR`, off).
//!
//! It is not part of this program: we ship no copy, name no place to get one,
//! and nothing of it is read but its version names. The launcher copies the
//! player's copy into [`SLOT`]; from there it is loaded by full path as
//! `OptiScaler.dll`, before the first DXGI object the game's frames go through
//! is made, so that its hooks see the swap chain. Only that place can be
//! switched: a copy beside `victory.exe` under a proxy name (`dxgi.dll`,
//! `winmm.dll`, `version.dll`) is one Windows loads for our own imports before
//! the program's first line.
//!
//! Which of our paths feeds it (by what its published parent does; its own
//! source is not published, so a run on a Radeon has to prove it):
//! - the upscaler: our FSR. We call AMD's runtime by its public API and it hooks
//!   those exports (`EnableFfxInputs`, on by default). NVIDIA's libraries are
//!   not asked, whatever card it makes DXGI name (`xiaohu_hle::mfg::radeon_tool`):
//!   DLSS, Reflex and the rest would come on together on a card without them;
//! - frame generation: our plain swap chain, with `FGInput=upscaler`. It makes
//!   the pictures and presents them itself, so ours is held off. Its `fsrfg`
//!   input answers our FSR frame generation with "done" and writes no picture
//!   (it means to show it from a swap chain of AMD's, which we do not make):
//!   ours is held off there too, and the log says what to set.
//!
//! It stays out: on a card it is not made for, beside MFG Unlocker or another
//! OptiScaler, and after it failed to load once or two starts with it ended
//! early ([`Record`]).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::fgtools::{self, OptiScaler, Route, Tool};

/// The slot's folder below the launcher's, and the file loaded from it.
const SLOT: [&str; 2] = ["amd-sdk", "AMDNR"];
const FILE: &str = "OptiScaler.dll";
/// Its neural runtimes, either of which draws the picture.
const RUNTIMES: [&str; 2] = ["MochizukiNrRuntime.dll", "LmxxfNrRuntime.dll"];
/// So many starts that ended early leave it out.
const MOST_DIED: u32 = 2;
/// A start came through once it lived this long and showed so many frames.
const THROUGH_AFTER: Duration = Duration::from_secs(180);
const THROUGH_FRAMES: u64 = 600;

/// The slot, from the program's own folder: the launcher's folder holds
/// `target\release\victory.exe`.
fn slot(exe_dir: &Path) -> PathBuf {
    let named = |dir: &Path, name: &str| dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case(name));
    let base = exe_dir
        .parent()
        .filter(|target| named(exe_dir, "release") && named(target, "target"))
        .and_then(Path::parent)
        .unwrap_or(exe_dir);
    base.join(SLOT[0]).join(SLOT[1])
}

/// The player's copy in the slot.
#[derive(Debug, Clone, PartialEq, Eq)]
struct OwnCopy {
    dll: PathBuf,
    /// Its version names say OptiScaler or AMDNR.
    named: bool,
    runtimes: Vec<&'static str>,
    ini: Option<OptiScaler>,
    /// What tells this copy from another one: the size and time of its DLL.
    mark: String,
}

fn find(slot: &Path) -> Option<OwnCopy> {
    let dll = slot.join(FILE);
    let meta = std::fs::metadata(&dll).ok().filter(std::fs::Metadata::is_file)?;
    let written = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    Some(OwnCopy {
        named: fgtools::identify(&dll) == Some(Tool::OptiScaler),
        runtimes: RUNTIMES.into_iter().filter(|name| slot.join(name).is_file()).collect(),
        ini: std::fs::read(slot.join("OptiScaler.ini"))
            .ok()
            .map(|bytes| fgtools::parse_ini(&String::from_utf8_lossy(&bytes))),
        mark: format!("{}-{written}", meta.len()),
        dll,
    })
}

/// What earlier starts with a copy came to, one small file among the logs.
/// Another copy, or one start with the switch off, begins anew.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Record {
    mark: String,
    /// Starts in a row that ended before they came through.
    died: u32,
    /// Windows' error where it did not load.
    failed: Option<u32>,
}

impl Record {
    fn parse(text: &str) -> Record {
        let value = |key: &str| text.lines().find_map(|line| line.trim().strip_prefix(key));
        Record {
            mark: value("copy=").unwrap_or_default().to_owned(),
            died: value("died=").and_then(|v| v.parse().ok()).unwrap_or(0),
            failed: value("failed=").and_then(|v| v.parse().ok()),
        }
    }

    fn text(&self) -> String {
        let failed = self.failed.map_or(String::new(), |code| format!("failed={code}\n"));
        format!("copy={}\ndied={}\n{failed}", self.mark, self.died)
    }

    /// The record as it counts for the copy `mark`.
    fn of(self, mark: &str) -> Record {
        if self.mark == mark { self } else { Record { mark: mark.to_owned(), ..Record::default() } }
    }
}

fn record_file() -> Option<PathBuf> {
    Some(xiaohu_core::Config::load().ok()?.logs_dir.join("amdnr-starts.txt"))
}

/// Why it is not loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Why {
    NoCopy,
    NotNamed,
    ModsOff,
    Card(String),
    /// MFG Unlocker, by its file name, which Windows loads.
    Unlocker(&'static str),
    /// Another OptiScaler, by its file name, which Windows loads.
    Beside(String),
    NoRecord,
    Failed(u32),
    Died(u32),
}

const AGAIN: &str = "to try it again, switch it off, start the game once and switch it on, or choose another copy";

impl std::fmt::Display for Why {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Why::NoCopy => write!(f, "there is no {FILE} in {}\\{} of the launcher's folder", SLOT[0], SLOT[1]),
            Why::NotNamed => write!(f, "the {FILE} there does not name itself as OptiScaler or AMDNR"),
            Why::ModsOff => write!(f, "mods are switched off (XIAOHU_NO_MODS=1)"),
            Why::Card(card) => write!(f, "it is made for Radeon RX 6000, 7000 and 9000 cards, and this one is {card}"),
            Why::Unlocker(name) => write!(
                f,
                "MFG Unlocker lies beside victory.exe as {name}, where Windows loads it, and the two never run together: take one of them out"
            ),
            Why::Beside(name) => {
                write!(f, "another OptiScaler lies beside victory.exe ({name}), where Windows loads it: take it out of there")
            }
            Why::NoRecord => write!(f, "no note of its starts can be written among the logs, so a start that dies with it would repeat"),
            Why::Failed(code) => write!(f, "Windows could not load it last time (error {code}); {AGAIN}"),
            Why::Died(times) => write!(f, "the last {times} starts with it ended early; {AGAIN}"),
        }
    }
}

/// What the decision is made of.
struct Seen<'a> {
    copy: Option<&'a OwnCopy>,
    no_mods: bool,
    card: Result<&'static str, String>,
    unlocker_beside: Option<&'static str>,
    optiscaler_beside: Option<String>,
    record: &'a Record,
}

/// Whether the copy is loaded: `Err` says why not. The card comes before what
/// lies about: on another card nothing the player takes out would help.
fn decide(seen: Seen) -> Result<(&OwnCopy, &'static str), Why> {
    let copy = seen.copy.ok_or(Why::NoCopy)?;
    if !copy.named {
        return Err(Why::NotNamed);
    }
    if seen.no_mods {
        return Err(Why::ModsOff);
    }
    let card = seen.card.map_err(Why::Card)?;
    if let Some(name) = seen.unlocker_beside {
        return Err(Why::Unlocker(name));
    }
    if let Some(name) = seen.optiscaler_beside {
        return Err(Why::Beside(name));
    }
    if let Some(code) = seen.record.failed {
        return Err(Why::Failed(code));
    }
    if seen.record.died >= MOST_DIED {
        return Err(Why::Died(seen.record.died));
    }
    Ok((copy, card))
}

/// What its `OptiScaler.ini` makes of frame generation here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Frames {
    /// Ours, as without it: it names no input or no output.
    Ours,
    /// Its own, from the upscaler's calls and our swap chain.
    Its,
    /// An input none of our paths on a Radeon feeds with a swap chain it knows.
    NotFed,
}

/// By the input and output named alone: `Enabled` can be turned on in its own
/// menu while the game runs, and both would generate then.
fn frames(ini: Option<&OptiScaler>) -> Frames {
    let Some(ini) = ini else { return Frames::Ours };
    let ini = OptiScaler { enabled: Some(true), ..ini.clone() };
    match (ini.route(), ini.input.as_deref()) {
        (Route::Off, _) => Frames::Ours,
        (_, Some("upscaler")) => Frames::Its,
        _ => Frames::NotFed,
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// What is in the slot, by file names.
fn contents(copy: &OwnCopy) -> String {
    let mut names = vec![FILE];
    if copy.ini.is_some() {
        names.push("OptiScaler.ini");
    }
    names.extend(&copy.runtimes);
    let runtime = if copy.runtimes.is_empty() {
        "; its neural runtime (MochizukiNrRuntime.dll or LmxxfNrRuntime.dll) is not there: unpack that zip into the same folder"
    } else {
        ""
    };
    format!("{}{runtime}", names.join(", "))
}

/// Loads the player's copy where it is switched on and may run. Whether it did.
/// Before MFG Unlocker, which stays out then, and before any mod.
pub fn load() -> bool {
    let asked = xiaohu_core::switch::on_either("XIAOHU_AMDNR", "VICTORY_AMDNR");
    let Some(bin) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf)) else {
        return false;
    };
    let copy = find(&slot(&bin));
    if let Some(copy) = &copy {
        tracing::info!(
            named = copy.named,
            "AMDNR: found in the slot (a copy of the player's, not part of xiaohu): {}",
            contents(copy)
        );
    }
    let file = record_file();
    if !asked {
        if let Some(file) = &file {
            let _ = std::fs::remove_file(file);
        }
        if copy.is_some() {
            tracing::info!("AMDNR: switched off (XIAOHU_AMDNR=1, or the launcher's page This PC, switches it on)");
            xiaohu_hle::mfg::note_radeon_tool("AMDNR: a copy is there, switched off.".to_owned());
        }
        return false;
    }
    let mark = copy.as_ref().map_or("", |copy| copy.mark.as_str());
    let record = file
        .as_ref()
        .and_then(|file| std::fs::read_to_string(file).ok())
        .map_or_else(Record::default, |text| Record::parse(&text))
        .of(mark);
    let decided = decide(Seen {
        copy: copy.as_ref(),
        no_mods: std::env::var("XIAOHU_NO_MODS").is_ok_and(|v| v.trim() == "1"),
        card: xiaohu_hle::mfg::radeon_tool_card(),
        unlocker_beside: fgtools::unlocker_proxy(&bin),
        optiscaler_beside: fgtools::found().optiscaler.as_ref().map(|(dll, _)| file_name(dll)),
        record: &record,
    });
    let (copy, card) = match decided {
        Ok(found) => found,
        Err(why) => return stays_out(&why),
    };
    // Written before the load: a start that dies in it counts too.
    let write = |record: &Record| {
        let file = file.as_ref()?;
        std::fs::create_dir_all(file.parent()?).ok()?;
        std::fs::write(file, record.text()).ok()
    };
    if write(&Record { died: record.died + 1, ..record.clone() }).is_none() {
        return stays_out(&Why::NoRecord);
    }
    if let Err(code) = crate::mods::load_from_its_folder(&copy.dll) {
        let _ = write(&Record { died: 0, failed: Some(code), ..record });
        let why = format!("Windows could not load it (error {code}); it is left out from the next start on; {AGAIN}");
        tracing::warn!("AMDNR: not loaded: {why}");
        eprintln!("AMDNR did not load: {why}.");
        xiaohu_hle::mfg::note_radeon_tool(format!("AMDNR: not loaded, Windows error {code}."));
        return false;
    }
    let frames = frames(copy.ini.as_ref());
    tracing::info!(
        card,
        starts_that_ended_early = record.died,
        "AMDNR: loaded {FILE} from the slot (Insert opens its menu, Home switches its picture). It is not ours, \
         and reports about this run belong to its makers. Single player only"
    );
    eprintln!("AMDNR loaded (your own copy; Insert opens its menu).");
    let note = match frames {
        Frames::Ours => {
            tracing::info!("AMDNR: frame generation stays xiaohu's: its OptiScaler.ini names no FGInput and FGOutput");
            "AMDNR: loaded; frame generation is xiaohu's."
        }
        Frames::Its => {
            tracing::info!("AMDNR: it generates the frames (FGInput=upscaler), so xiaohu's own frame generation is held off");
            "AMDNR: loaded; it generates the frames itself (Insert: its menu), and xiaohu's own frame generation is held off."
        }
        Frames::NotFed => {
            tracing::warn!(
                "AMDNR: its frame generation gets nothing here with this FGInput: set [FrameGen] FGInput=upscaler in \
                 its OptiScaler.ini, or FGInput=nofg to use xiaohu's. Until then xiaohu's own is held off, as the \
                 two would answer each other"
            );
            "AMDNR: loaded; its FGInput does not work here (set upscaler, or nofg for xiaohu's frame generation)."
        }
    };
    xiaohu_hle::mfg::note_radeon_tool(note.to_owned());
    xiaohu_hle::mfg::radeon_tool_loaded(frames != Frames::Ours);
    if let Some(file) = file {
        watch(file, Record { died: 0, ..record });
    }
    true
}

fn stays_out(why: &Why) -> bool {
    tracing::warn!("AMDNR: not loaded: {why}");
    eprintln!("AMDNR is not loaded: {why}.");
    xiaohu_hle::mfg::note_radeon_tool(format!("AMDNR: not loaded: {why}."));
    false
}

/// Takes this start off the record once it came through, or ended in order.
fn watch(file: PathBuf, clean: Record) {
    let text = clean.text();
    let (at_end, words) = (file.clone(), text.clone());
    xiaohu_hle::modules::lifecycle::on_orderly_shutdown(Box::new(move || {
        let _ = std::fs::write(at_end, words);
    }));
    let began = Instant::now();
    let _ = std::thread::Builder::new().name("amdnr-start".to_owned()).spawn(move || {
        while !came_through(began.elapsed(), xiaohu_gpu::frame::current()) {
            std::thread::sleep(Duration::from_secs(5));
        }
        if std::fs::write(file, text).is_ok() {
            tracing::info!("AMDNR: the start came through with it");
        }
    });
}

fn came_through(lived: Duration, frames: u64) -> bool {
    lived >= THROUGH_AFTER && frames >= THROUGH_FRAMES
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copy() -> OwnCopy {
        OwnCopy {
            dll: PathBuf::from(FILE),
            named: true,
            runtimes: vec![RUNTIMES[0]],
            ini: None,
            mark: "10-20".to_owned(),
        }
    }

    fn seen<'a>(copy: &'a OwnCopy, record: &'a Record) -> Seen<'a> {
        Seen { copy: Some(copy), no_mods: false, card: Ok("RDNA3"), unlocker_beside: None, optiscaler_beside: None, record }
    }

    #[test]
    fn the_slot_is_in_the_launchers_folder() {
        let want = |base: &str| Path::new(base).join("amd-sdk").join("AMDNR");
        let release = Path::new("Xiaohu").join("target").join("release");
        assert_eq!(slot(&release), want("Xiaohu"));
        assert_eq!(slot(Path::new("Xiaohu")), want("Xiaohu"));
        let other = Path::new("game").join("release");
        assert_eq!(slot(&other), other.join("amd-sdk").join("AMDNR"));
    }

    #[test]
    fn every_reason_to_stay_out_and_the_card_comes_first() {
        let (good, clean) = (copy(), Record::default());
        assert_eq!(decide(seen(&good, &clean)), Ok((&good, "RDNA3")));
        assert_eq!(decide(Seen { copy: None, ..seen(&good, &clean) }), Err(Why::NoCopy));
        let other = OwnCopy { named: false, ..copy() };
        assert_eq!(decide(seen(&other, &clean)), Err(Why::NotNamed));
        assert_eq!(decide(Seen { no_mods: true, ..seen(&good, &clean) }), Err(Why::ModsOff));
        let card = Seen { card: Err("an NVIDIA card".to_owned()), unlocker_beside: Some("winmm.dll"), ..seen(&good, &clean) };
        assert_eq!(decide(card), Err(Why::Card("an NVIDIA card".to_owned())));
        assert_eq!(decide(Seen { unlocker_beside: Some("dxgi.dll"), ..seen(&good, &clean) }), Err(Why::Unlocker("dxgi.dll")));
        let beside = Seen { optiscaler_beside: Some("dxgi.dll".to_owned()), ..seen(&good, &clean) };
        assert_eq!(decide(beside), Err(Why::Beside("dxgi.dll".to_owned())));
    }

    #[test]
    fn two_starts_that_died_or_one_failed_load_leave_it_out_until_the_copy_changes() {
        let good = copy();
        let after = |died, failed| Record { mark: good.mark.clone(), died, failed };
        assert!(decide(seen(&good, &after(1, None))).is_ok());
        assert_eq!(decide(seen(&good, &after(2, None))), Err(Why::Died(2)));
        assert_eq!(decide(seen(&good, &after(0, Some(126)))), Err(Why::Failed(126)));
        for record in [after(2, None), after(0, Some(126)), Record::default()] {
            assert_eq!(Record::parse(&record.text()), record);
        }
        assert_eq!(after(2, None).of("10-20").died, 2);
        assert_eq!(after(2, Some(5)).of("11-21"), Record { mark: "11-21".to_owned(), ..Record::default() });
        assert_eq!(Record::parse("nonsense\ndied=x"), Record::default());
    }

    #[test]
    fn a_start_came_through_only_with_time_and_frames() {
        assert!(!came_through(THROUGH_AFTER, 10));
        assert!(!came_through(Duration::from_secs(20), 5000));
        assert!(came_through(THROUGH_AFTER, THROUGH_FRAMES));
    }

    #[test]
    fn whose_frames_they_are_by_the_input_and_output_named() {
        let of = |text: &str| frames(Some(&fgtools::parse_ini(text)));
        assert_eq!(frames(None), Frames::Ours);
        assert_eq!(of("[FrameGen]\nEnabled=true\nFGInput=auto\nFGOutput=auto"), Frames::Ours);
        assert_eq!(of("[FrameGen]\nEnabled=true\nFGInput=nofg\nFGOutput=xefg"), Frames::Ours);
        // Off in the file: its menu can switch it on while the game runs.
        assert_eq!(of("[FrameGen]\nEnabled=false\nFGInput=upscaler\nFGOutput=fsrfg"), Frames::Its);
        assert_eq!(of("[FrameGen]\nEnabled=true\nFGInput=Upscaler\nFGOutput=xefg"), Frames::Its);
        for input in ["fsrfg", "dlssg", "nukems", "nvngxfg"] {
            assert_eq!(of(&format!("[FrameGen]\nEnabled=true\nFGInput={input}\nFGOutput=xefg")), Frames::NotFed, "{input}");
        }
    }

    #[test]
    fn a_made_up_copy_is_found_and_told_by_file_names_only() {
        let dir = std::env::temp_dir().join(format!("xiaohu-amdnr-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(find(&dir), None);
        std::fs::write(dir.join(FILE), fgtools::made_up_dll(&[("ProductName", "OptiScaler")])).unwrap();
        let bare = find(&dir).expect("found");
        assert!(bare.named && bare.runtimes.is_empty() && bare.ini.is_none());
        assert!(contents(&bare).contains("is not there"), "{}", contents(&bare));
        std::fs::write(dir.join(RUNTIMES[1]), b"x").unwrap();
        std::fs::write(dir.join("OptiScaler.ini"), b"[FrameGen]\nFGInput=upscaler\nFGOutput=fsrfg\n").unwrap();
        let whole = find(&dir).expect("found");
        assert_eq!(contents(&whole), "OptiScaler.dll, OptiScaler.ini, LmxxfNrRuntime.dll");
        assert_eq!(frames(whole.ini.as_ref()), Frames::Its);
        // An MFG Unlocker is found under every name Windows loads it by.
        assert_eq!(fgtools::unlocker_proxy(&dir), None);
        std::fs::write(dir.join("version.dll"), fgtools::made_up_dll(&[("ProductName", "MFG Unlocker")])).unwrap();
        assert_eq!(fgtools::unlocker_proxy(&dir), Some("version.dll"));
        std::fs::write(dir.join(FILE), fgtools::made_up_dll(&[("ProductName", "Something else")])).unwrap();
        assert!(!find(&dir).expect("found").named);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_reasons_name_no_folder_of_the_players() {
        let all = [
            Why::NoCopy, Why::NotNamed, Why::ModsOff, Why::Card("an Intel card".to_owned()), Why::Unlocker("dxgi.dll"),
            Why::Beside("dxgi.dll".to_owned()), Why::NoRecord, Why::Failed(126), Why::Died(2),
        ];
        for why in all {
            let said = why.to_string();
            assert!(!said.contains(":\\") && !said.ends_with('.'), "{said}");
        }
    }
}
