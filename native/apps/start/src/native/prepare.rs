//! The pipelines made before play: the game's program once more, told to compile everything it lacks and to end (`XIAOHU_NATIVE_PC_RENDER_COMPILE`;
//! `native/docs/PC_RENDER.md`, "Pipelines before play"). It has to be that program at that path, for Windows keeps half of the work for the path alone.
//!
//! How far it is stands in a page of memory it shares with the process that started it ([`Sheet`]), here with `xiaohu-native native-prepare`, which prints
//! it for the window. Whoever ends that, ends the compiling: what is made is kept, and the next time goes on there.
//!
//! **Behind the game and not beside it**: the files of what is kept have one writer, so a game that runs beside the compiling would keep nothing. After
//! "Play now", and after a first session that had no list of pipelines yet (before that one only what needs no list is made), `xiaohu-native native-later` therefore waits until the game is closed, goes on at idle priority without a window, and gives way to the next
//! start ([`stop_later`]).

use std::fs::{File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
};
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};

use xiaohu_native_core::Awake;

use crate::steps::{self, line};

/// Says for which card, driver, runtime and programs everything was made.
const DONE: &str = "prepared.txt";
/// Left by a setup that made what it could and not everything, with the reason, for the start right behind it.
const LOOKED: &str = "looked.txt";
const RIGHT_BEHIND: Duration = Duration::from_secs(5 * 60);
/// Held open by the process that makes the rest behind the game, and the file that asks it to stop.
const LOCK: &str = "preparing.lock";
const STOP: &str = "preparing.stop";
/// The pipelines this driver's compiler crashes on, in the cache: a line that says for which card and driver, and one for each.
const BROKEN: &str = "pipelines/pc/broken.txt";
/// One of them that is not to be tried again. All others are, before the next play: also those of 4.0.0, which wrote nothing there (`native/`'s
/// `render/broken.rs`).
const FOR_GOOD: &str = " for good: ";
/// The lists of the engine's pipelines in the cache: what the native program saw it create, and Xiaohu Native.
const LISTS: [&str; 2] = ["pipelines/pc/created.bin", "pipelines/created-pipelines.bin"];
/// What they grow by in a session that met something new here and there; the program itself sees to that much (some 600 bytes a pipeline).
pub(super) const LITTLE: u64 = 512 << 10;
/// What it takes on the cache's disk, and what the game's program leaves free there itself.
const ROOM: u64 = 7 << 30;
/// Of that, what the game's program leaves free (`native/`'s `roomy`), and a little to go on with.
const LEFT: u64 = (4 << 30) + (512 << 20);
/// What is kept of the pipelines, and the list of it. Each begins with so many bytes that say for which card; without more there is nothing in it.
const KEPT: [&str; 2] = ["pipelines/pc/pipelines.bin", "pipelines/pc/pipelines.list"];
const HEAD: u64 = 64;
/// Ended normally, and something is still missing.
const NOT_ALL: i32 = 3;
/// How long the compiler has to end what it has begun; and until the first number comes, how long nothing may be heard (`native/`'s `prepare.rs`).
const PATIENCE: Duration = Duration::from_secs(12);
const SILENT: Duration = Duration::from_secs(120);
const LOOK: Duration = Duration::from_millis(200);

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const IDLE_PRIORITY_CLASS: u32 = 0x40;

/// The switches that choose the forms of an NVIDIA card's programs (`native/`'s `render/nvidia.rs`), and the one for the pipelines runs usually draw with
/// (its `render/usual.rs`).
const FORMS: [&str; 25] = [
    "XIAOHU_NATIVE_GROUND_PLANTS",
    "XIAOHU_NATIVE_BONED_THINGS",
    "XIAOHU_NATIVE_LEAVES",
    "XIAOHU_NATIVE_LIGHT_FORMS",
    "XIAOHU_NATIVE_FOG_MARCH",
    "XIAOHU_NATIVE_RAY_JOBS",
    "XIAOHU_NATIVE_SKIP_HIDDEN",
    "XIAOHU_NATIVE_SKIP_HIDDEN_PLANTS",
    "XIAOHU_NATIVE_GRASS_NEAR",
    "XIAOHU_NATIVE_GROUP_VOTE",
    "XIAOHU_NATIVE_FAR_LEAVES",
    "XIAOHU_NATIVE_WIDE_LOADS",
    "XIAOHU_NATIVE_WIDE_PAIRS",
    "XIAOHU_NATIVE_PAIR_PACK",
    "XIAOHU_NATIVE_MESH_TRIM",
    "XIAOHU_NATIVE_AS_TRANSLATED",
    "XIAOHU_NATIVE_USUAL_LIST",
    // (No form, but another program in a pipeline all the same: `render/renewed.rs`, `render/faster_rays.rs`, `engine/parts.rs`.)
    "XIAOHU_NATIVE_FAST_SUN_ALPHA",
    "XIAOHU_NATIVE_FASTER_RAYLESS",
    "XIAOHU_NATIVE_CULL_READS",
    "XIAOHU_NATIVE_SMALL_MESHLETS",
    "XIAOHU_NATIVE_SHORT_LEAVES",
    "XIAOHU_NATIVE_SAVINGS",
    "XIAOHU_NATIVE_FAST_SUN_CHEQUERED",
    // (The G-buffer's single-target form before play: `render/ahead.rs`.)
    "XIAOHU_NATIVE_PC_RENDER_SINGLE_TARGET",
];

/// What the pipelines are made for.
fn name(card: &str, folder: &Path) -> String {
    let file = |name: &str| {
        let is = std::fs::metadata(folder.join(name)).ok();
        let time = is.as_ref().and_then(|m| m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |t| t.as_nanos());
        format!("{} {time}", is.map_or(0, |m| m.len()))
    };
    // (The engine carries a list of pipelines itself, and says what is made of it: another engine has it looked through once more, some seconds.)
    // (And half of what is made is kept for the program's path alone.)
    let mut of = [card, &folder.join(super::PROGRAM).to_string_lossy(), &file("render.pack"), &file("render.pipelines"), &file("D3D12/D3D12Core.dll"), &file("xiaohu_native.dll")].join("\n");
    // (What mods brought. Named only where it is, so that nobody else has everything looked through again.)
    if folder.join("render.more.pack").is_file() {
        of += &format!("\n{}", file("render.more.pack"));
    }
    // (So with the switches for an NVIDIA card's own forms, `render/nvidia.rs`: another word, other pipelines.)
    for switch in FORMS {
        if let Some(said) = std::env::var(switch).ok().map(|v| v.trim().to_ascii_lowercase()).filter(|v| !v.is_empty()) {
            of += &format!("\n{switch}={said}");
        }
    }
    blake3::hash(of.as_bytes()).to_hex().to_string()
}

/// One round of compiling.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Job {
    pub(super) program: PathBuf,
    /// How many, in the words of the program that compiles (`super::threads`).
    pub(super) threads: String,
    pub(super) log: Option<PathBuf>,
    /// The card and its driver ([`super::card`]).
    pub(super) card: String,
    pub(super) cache: PathBuf,
    /// The game will draw with what "Faster ray tracing on NVIDIA" asks for (`super::faster_rays`). The program that compiles reads the same row itself.
    pub(super) faster_rays: bool,
    /// The game will draw with what "Leaner drawing of objects on NVIDIA" asks for (`super::leaner_objects`). The program that compiles reads the same row itself.
    pub(super) leaner_objects: bool,
    /// Ray tracing is off on an NVIDIA card, where 4.3.2 `SAVINGS` turns on rayless programs (`FASTER_RAYLESS`, `CLOSER_PLANTS`).
    pub(super) without_rays: bool,
}

/// Say so in a job's command line; else there is a `-`.
const FASTER_RAYS: &str = "faster-rays";
const LEANER_OBJECTS: &str = "leaner-objects";
const WITHOUT_RAYS: &str = "without-rays";

impl Job {
    fn folder(&self) -> &Path {
        self.program.parent().unwrap_or(Path::new("."))
    }

    /// `xiaohu-native <what>` with this job. The other half is [`Self::read`].
    pub(super) fn command(&self, what: &str) -> Result<Command> {
        let mut other = Command::new(std::env::current_exe()?);
        other.arg(what).arg(&self.program).arg(&self.threads).arg(self.log.as_deref().unwrap_or(Path::new("-"))).arg(&self.card).arg(&self.cache);
        other.arg(if self.faster_rays { FASTER_RAYS } else { "-" });
        other.arg(if self.leaner_objects { LEANER_OBJECTS } else { "-" });
        other.arg(if self.without_rays { WITHOUT_RAYS } else { "-" });
        Ok(other)
    }

    /// What the pipelines are made for in this job. (The rows are named only where they are on: nobody else has everything looked through again for them.)
    fn made_for(&self) -> String {
        let mut of = self.card.clone();
        if self.faster_rays {
            of += &format!("\n{FASTER_RAYS}");
        }
        if self.leaner_objects {
            of += &format!("\n{LEANER_OBJECTS}");
        }
        if self.without_rays {
            of += &format!("\n{WITHOUT_RAYS}");
        }
        name(&of, self.folder())
    }

    pub(super) fn read(given: &[PathBuf]) -> Result<Job> {
        let [program, threads, log, card, cache, faster_rays, leaner_objects, without_rays] = given else { bail!("not such a job: {given:?}") };
        Ok(Job {
            program: program.clone(),
            threads: threads.to_str().filter(|n| *n == "one" || n.parse::<usize>().is_ok()).context("the number of threads")?.to_owned(),
            log: (log != Path::new("-")).then(|| log.clone()),
            card: card.to_string_lossy().into_owned(),
            cache: cache.clone(),
            faster_rays: faster_rays == Path::new(FASTER_RAYS),
            leaner_objects: leaner_objects == Path::new(LEANER_OBJECTS),
            without_rays: without_rays == Path::new(WITHOUT_RAYS),
        })
    }

    fn lists(&self) -> impl Iterator<Item = u64> {
        let all = [self.folder().join(super::making::LIST)].into_iter().chain(LISTS.map(|list| self.cache.join(list)));
        all.map(|list| std::fs::metadata(list).map_or(0, |m| m.len()))
    }

    /// Whether anybody knows what the engine creates. (A list begins with eight bytes that say what it is.)
    pub(super) fn has_list(&self) -> bool {
        self.lists().any(|bytes| bytes > 8)
    }

    /// (Somebody may have emptied the cache since. The game's program looks closer by itself.)
    pub(super) fn is_done(&self) -> bool {
        let note = std::fs::read_to_string(self.folder().join(DONE)).unwrap_or_default();
        let said: Vec<&str> = note.split_whitespace().collect();
        let [of, lists, then @ ..] = &said[..] else { return false };
        let tries = std::fs::read_to_string(self.cache.join(BROKEN)).is_ok_and(|list| list.lines().skip(1).any(|line| !line.contains(FOR_GOOD)));
        // (They only grow. Shorter ones, or none: a scanner took one, or the PC went off before all was on the disk. Notes from before do not say how long
        // they were.)
        let (now, then) = (self.kept(), then.iter().map(|bytes| bytes.parse::<u64>().unwrap_or(u64::MAX)).chain([0; KEPT.len()]));
        !tries
            && *of == self.made_for()
            && lists.parse::<u64>().is_ok_and(|bytes| self.lists().sum::<u64>() <= bytes + LITTLE)
            && now.into_iter().zip(then).all(|(now, then)| now > HEAD && now >= then)
    }

    /// How long what is kept of the pipelines and its list are.
    fn kept(&self) -> [u64; KEPT.len()] {
        KEPT.map(|file| std::fs::metadata(self.cache.join(file)).map_or(0, |file| file.len()))
    }

    /// Whether anything compiled is kept on disk: both files hold more than their header.
    pub(super) fn has_compiled(&self) -> bool {
        self.kept().into_iter().all(|bytes| bytes > HEAD)
    }

    /// Writes down that everything is made. `of`: what it is made for; `lists`: how long the lists were that say what there is.
    fn is_all_made(&self, of: &str, lists: u64) -> std::io::Result<()> {
        let [code, list] = self.kept();
        super::put(&self.folder().join(DONE), format!("{of} {lists} {code} {list}").as_bytes())
    }

    /// Writes down that this setup made what it could, and why that is not everything. (The launcher starts the game right behind it, and has no window for
    /// that any more: the same would be tried once more, for minutes, and nobody would see it.)
    pub(super) fn looked(&self, why: &str) {
        let _ = super::put(&self.folder().join(LOOKED), format!("{}\n{why}", self.made_for()).as_bytes());
    }

    /// Why the setup just before this start left some; once.
    pub(super) fn just_looked(&self) -> Option<String> {
        let file = self.folder().join(LOOKED);
        let age = std::fs::metadata(&file).ok()?.modified().ok()?.elapsed().unwrap_or_default();
        let said = std::fs::read_to_string(&file).unwrap_or_default();
        forget_look(self.folder());
        let (of, why) = said.split_once('\n')?;
        (age < RIGHT_BEHIND && of == self.made_for()).then(|| why.to_owned())
    }

    pub(super) fn no_room(&self) -> Option<String> {
        if let Err(why) = std::fs::create_dir_all(&self.cache) {
            return Some(format!("nothing can be kept in {}: {why}", self.cache.display()));
        }
        let needs = needs(super::making::size(&self.cache.join("pipelines/pc")));
        let free = super::free(&self.cache).filter(|free| *free < needs)?;
        Some(format!("that takes {} on the disk of {}, and {} are free", super::gigabytes(needs), self.cache.display(), super::gigabytes(free)))
    }

    /// `xiaohu-native native-prepare`. Without a list of pipelines it has done its work when what needs none is made (`native/`'s `prepare.rs`); that is not
    /// everything, so nothing is written down of it.
    /// (The launcher puts the file [`STOP`] there when the player stops it: what is begun is ended then, and the driver's own files go, as at any end.)
    pub(super) fn before_play(&self) -> Result<i32> {
        let stop = self.folder().join(STOP);
        let _ = std::fs::remove_file(&stop);
        let (first, last) = (!self.has_list(), std::cell::Cell::new(Far::default()));
        let whole = self.compile(0, &|far| {
            last.set(far);
            let Far { missing, made, work, done, .. } = far;
            let part = 1 + THROUGH.load(Ordering::Acquire);
            println!("{}", line(part, part, "preload.step.build", (done.into(), work.into()), (missing > 0).then_some((made.into(), missing.into()))));
            !stop.exists()
        })?;
        let _ = std::fs::remove_file(&stop);
        let over = whole || first && last.get().all_made();
        if over {
            println!("{}", steps::DONE);
        }
        Ok(if over { 0 } else { NOT_ALL })
    }

    /// `xiaohu-native native-later`.
    pub(super) fn behind_the_game(&self) -> Result<i32> {
        // (Another one waits already.)
        let Some(_lock) = held(&self.folder().join(LOCK)) else { return Ok(0) };
        let stop = self.folder().join(STOP);
        let _ = std::fs::remove_file(&stop);
        // The game may start itself again: it is closed when nothing has run for a while.
        let mut closed = None::<Instant>;
        while closed.is_none_or(|since| since.elapsed() < Duration::from_secs(10)) {
            if stop.exists() {
                return Ok(0);
            }
            closed = if super::runs(&self.program) { None } else { closed.or_else(|| Some(Instant::now())) };
            std::thread::sleep(Duration::from_secs(1));
        }
        // (`XIAOHU_NATIVE_GAME_DIR`: as the game's program was given it.)
        let game = PathBuf::from(std::env::var_os("XIAOHU_NATIVE_GAME_DIR").unwrap_or_default()).join(super::GAME);
        super::list(self.folder(), &game, &crate::pipeline_list::lists_in(&self.cache.join("pipelines")));
        if !self.has_list() || self.no_room().is_some() {
            return Ok(NOT_ALL);
        }
        Ok(if self.compile(IDLE_PRIORITY_CLASS, &|_| !stop.exists())? { 0 } else { NOT_ALL })
    }

    /// Has everything compiled that is missing; whether nothing is, afterwards, which is written down then.
    fn compile(&self, priority: u32, look: &dyn Fn(Far) -> bool) -> Result<bool> {
        let mut other = Command::new(&self.program);
        other.current_dir(self.folder()).env("XIAOHU_NATIVE_PC_RENDER_COMPILE", &self.threads);
        if let Some(log) = &self.log {
            other.env("XIAOHU_NATIVE_LOG_FILE", log);
        }
        other.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).creation_flags(CREATE_NO_WINDOW | priority);
        let (of, lists) = (self.made_for(), self.lists().sum::<u64>());
        // (What an earlier one left there is not this one's.)
        let _ = std::fs::remove_file(self.folder().join(super::LOG_BESIDE));
        let (crashes, came) = with_sheet(other, super::card::kind(&self.card).starts_with("amd-"), look);
        if crashes > 0 {
            for line in broken(&std::fs::read_to_string(self.cache.join(BROKEN)).unwrap_or_default()) {
                println!("{line}");
            }
        }
        // (Its exit code says little: the reason is in its log.)
        let why = || match super::said(self.log.as_deref(), self.folder()) {
            Some((_, text)) => super::cannot(&text),
            None => super::label::says(&self.program),
        };
        let whole = came.map_err(|e| {
            if e.to_string() == TOO_LONG {
                return e;
            }
            why().map_or(e, |why| anyhow::anyhow!("the program that makes the pipelines cannot start: {why}"))
        })?;
        if whole {
            self.is_all_made(&of, lists)?;
        }
        Ok(whole)
    }
}

/// A setup looks itself.
pub(super) fn forget_look(folder: &Path) {
    let _ = std::fs::remove_file(folder.join(LOOKED));
}

/// The room the rest takes, where so many bytes are there already.
fn needs(there: u64) -> u64 {
    ROOM.saturating_sub(there).max(LEFT)
}

/// What there is to say of the list of pipelines the driver's compiler crashes on.
fn broken(list: &str) -> Vec<String> {
    const TOLD: usize = 40;
    let all: Vec<&str> = list.lines().skip(1).collect();
    if all.is_empty() {
        return vec!["native         no single pipeline was found that the driver's compiler crashes on".to_owned()];
    }
    let first = format!("native         {} pipelines are left out, because this driver's compiler crashes on them:", all.len());
    [first].into_iter().chain(all.iter().take(TOLD).map(|line| format!("native         left out: {line}"))).collect()
}

/// Without a window, and with a life of its own.
pub(super) fn alone(other: &mut Command) -> &mut Command {
    other.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).creation_flags(CREATE_NO_WINDOW | IDLE_PRIORITY_CLASS)
}

/// The file, open for nobody else until it is dropped.
fn held(file: &Path) -> Option<File> {
    OpenOptions::new().write(true).create(true).truncate(false).share_mode(0).open(file).ok()
}

/// Has the process that works behind the last game stop, if there is one, and waits for it.
pub(super) fn stop_later(folder: &Path) {
    let (lock, stop) = (folder.join(LOCK), folder.join(STOP));
    if !lock.exists() || held(&lock).is_some() {
        return;
    }
    println!("native         pipelines are being made in the background: that stops now");
    if std::fs::write(&stop, b"").is_err() {
        return;
    }
    let began = Instant::now();
    while held(&lock).is_none() && began.elapsed() < PATIENCE + Duration::from_secs(5) {
        std::thread::sleep(LOOK);
    }
    let _ = std::fs::remove_file(&stop);
}

// ---- What the two processes tell each other ----------------------------------------------------------------------------------------------

/// How far it is: how many pipelines were looked at, how many are missing and made, and the same two by what they cost.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Far {
    looked: u32,
    missing: u32,
    made: u32,
    work: u32,
    done: u32,
}

impl Far {
    /// It has looked, and all it found missing is done.
    fn all_made(self) -> bool {
        self.looked > 0 && self.made == self.missing
    }
}

/// The page as `native/`'s `render/prepare.rs` has it: both have to be the same.
#[repr(C)]
struct Sheet {
    far: [AtomicU32; 5],
    stop: AtomicU32,
    whole: AtomicU32,
    /// The names of the driver's files, which the game's program asks for itself.
    len: AtomicU32,
    text: [AtomicU8; 16 << 10],
    /// So many pipelines were found that the driver's compiler crashes on, by all processes that had this page.
    listed: AtomicU32,
    /// What each thread compiles, for the next process when this one crashes: only they read it.
    _hand: [AtomicU64; 1920],
}
/// (`native/` has the same number.)
const _: () = assert!(size_of::<Sheet>() == 31_784);

/// Where the program looks for the page's handle and that of the process that started it.
const SHARED: &str = "XIAOHU_NATIVE_SHARED";

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: ours, once.
        unsafe { CloseHandle(self.0) };
    }
}

struct Shared {
    memory: Handle,
    at: *const Sheet,
}

impl Shared {
    fn new() -> Result<Shared> {
        let inherited = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: std::ptr::null_mut(), bInheritHandle: 1 };
        // SAFETY: a plain creation: memory without a file or a name, all noughts.
        let memory = unsafe { CreateFileMappingW(INVALID_HANDLE_VALUE, &inherited, PAGE_READWRITE, 0, size_of::<Sheet>() as u32, std::ptr::null()) };
        if memory.is_null() {
            return Err(std::io::Error::last_os_error()).context("memory for two processes");
        }
        let memory = Handle(memory);
        // SAFETY: a view of all of it.
        let at = unsafe { MapViewOfFile(memory.0, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, size_of::<Sheet>()) }.Value;
        if at.is_null() {
            return Err(std::io::Error::last_os_error()).context("memory for two processes");
        }
        Ok(Shared { memory, at: at.cast() })
    }

    fn sheet(&self) -> &Sheet {
        // SAFETY: a view as large as a sheet, there as long as this; it is all atomics, for which any bytes will do.
        unsafe { &*self.at }
    }

    /// The driver's files that process had open, below `AppData\Local`.
    fn names(&self) -> Vec<String> {
        let sheet = self.sheet();
        let len = (sheet.len.load(Ordering::Acquire) as usize).min(sheet.text.len());
        let text: Vec<u8> = sheet.text[..len].iter().map(|b| b.load(Ordering::Relaxed)).collect();
        String::from_utf8_lossy(&text).lines().map(str::to_owned).collect()
    }

    fn far(&self) -> Far {
        let [looked, missing, made, work, done] = std::array::from_fn(|i| self.sheet().far[i].load(Ordering::Acquire));
        Far { looked, missing, made, work, done }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        // SAFETY: the view made in `new`, once.
        unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.at.cast_mut().cast() }) };
    }
}

/// Where the driver's files may lie: the user's folder for such things, by the variable and where Windows has it by itself. (A start with another variable
/// changes nothing for the driver.)
fn locals() -> Vec<PathBuf> {
    let of = |name: &str| std::env::var_os(name).filter(|at| !at.is_empty()).map(PathBuf::from);
    let mut all: Vec<_> = of("LOCALAPPDATA").into_iter().chain(of("USERPROFILE").map(|home| home.join(r"AppData\Local"))).collect();
    all.dedup();
    all
}

/// Deletes what NVIDIA's driver kept by itself for the process that compiled, as the game's program does when it had that done (`native/`'s
/// `render/driver.rs`, `forget`): it is of no use, and the game would read it whole, gigabytes of it. A first session without a list does not look itself.
fn forget(local: &Path, names: &[String]) {
    let is_one = |name: &&String| {
        let number = name.strip_prefix(r"NVIDIA\DXCache\").and_then(|name| name.strip_suffix(".nvph"));
        number.is_some_and(|n| (1..=16).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_hexdigit()))
    };
    for name in names.iter().filter(is_one) {
        let _ = std::fs::remove_file(local.join(name));
    }
}

/// The processes that compile, one after another: when one crashes, the next goes on, and how far they are counts for all of them together.
#[derive(Default)]
struct Runs {
    crashes: u32,
    /// Crashes and ends over a pipeline the driver does not come back from.
    restarts: u32,
    /// Of those, the ends where nothing was wrong ([`ONCE_MORE`]).
    through: u32,
    /// So many of them one after another that made nothing and found nothing out.
    idle: u32,
    listed: u32,
    /// So many of them one after another ended over a pipeline the driver does not come back from, and none was found out; and the time all such took.
    endless: u32,
    waited: Duration,
    /// What those that crashed had made, and the same by what it costs.
    made: u32,
    done: u32,
    shown: Far,
}

impl Runs {
    /// With more crashes than this it is the driver or the PC, and not some pipelines. (`native/` has the same number.)
    const MOST: u32 = 45;
    const IDLE: u32 = 3;
    /// Each of these took minutes. After so many that found nothing out, or so much time for all, the game begins, and the next start goes on: what was found
    /// stays on the list. (One such pipeline takes two of them: among others, and alone. Then it is found, and the next has its own two.)
    const MOST_ENDLESS: u32 = 4;
    const PATIENCE: Duration = Duration::from_secs(40 * 60);
    /// No more than this counts of one that found nothing out: before that, and on the other threads, it did its work.
    const AMONG: Duration = Duration::from_secs(5 * 60);

    /// How far all of them are, when this one is so far. `over`: it has ended, and not because somebody wanted that.
    fn far(&mut self, now: Far, over: bool) -> Far {
        let Far { looked, missing, made, work, done } = now;
        // (While another one looks for what is missing, it stays as it was.)
        if self.restarts == 0 || missing > 0 || over && looked > 0 {
            self.shown = Far { looked, missing: self.made + missing, made: self.made + made, work: self.done + work, done: self.done + done };
        }
        self.shown
    }

    /// One ended that was so far; `listed` pipelines were found to be the cause by now; `endless`: it ended over a pipeline the driver does not come back
    /// from (which has its own limit, [`Self::waited_enough`]). Whether to start another.
    fn again(&mut self, now: Far, listed: u32, endless: bool) -> bool {
        self.restarts += 1;
        let moved = now.made > 0 || listed > self.listed;
        if !endless {
            self.crashes += 1;
            self.idle = if moved { 0 } else { self.idle + 1 };
        } else if moved {
            self.idle = 0;
        }
        (self.listed, self.made, self.done) = (listed, self.made + now.made, self.done + now.done);
        self.crashes < Self::MOST && self.idle < Self::IDLE
    }

    /// One ended with this code after so long, having made `made` pipelines and found `listed` by now. Whether that is enough of waiting for a driver that
    /// does not come back. (Asked before [`Self::again`], and only AMD's compiler ends one so.)
    fn waited_enough(&mut self, code: Option<i32>, listed: u32, made: u32, took: Duration) -> bool {
        if code != Some(NO_END as i32) {
            return false;
        }
        let found = listed > self.listed;
        self.endless = if found { 0 } else { self.endless + 1 };
        // (When nothing was made, all of `took` went to waiting, also when tight memory doubled the limit.)
        self.waited += if found || made == 0 { took } else { took.min(Self::AMONG) };
        self.endless >= Self::MOST_ENDLESS || self.waited >= Self::PATIENCE
    }
}

/// Whether a process that ended so crashed: Windows ended it for an error (0xc...). One that was ended from outside, or ended itself, has another code;
/// a console that was closed and a session that ends have these three. (`amds`: with AMD's compiler what Windows calls a warning, 0x8..., counts too, and
/// the 3 a library ends the process with that gives up. As `native/`'s `render/prepare.rs` has it.)
pub(super) fn crashed(ended: ExitStatus, amds: bool) -> bool {
    const FROM_OUTSIDE: [u32; 3] = [0xc000_013a, 0xc000_0142, 0xc000_026b];
    let is = |code: u32| code >> 30 == 3 || amds && (code >> 30 == 2 || code == 3);
    ended.code().is_some_and(|code| is(code as u32) && !FROM_OUTSIDE.contains(&(code as u32)))
}

/// How the program ends that finds the driver does not come back from a pipeline, and so long nothing at all may come of it with AMD's compiler (`native/`'s
/// `render/prepare.rs` has both).
const NO_END: u32 = 0xc000_0194;
/// How it ends when nothing is wrong and another one is to go on behind it, with AMD's compiler alone (there too: `Proof`).
const ONCE_MORE: u32 = 0x8000_0b5e;
const NOTHING_CAME: Duration = Duration::from_secs(15 * 60);

/// Why the game begins though that is not over. (Nothing is wrong with the game or the PC: no word of a crash.)
const TOO_LONG: &str = "some pipelines take this driver too long. They are left out for now, the game begins, and the next start goes on there";

/// The same reason where the game does not begin over it.
pub(super) fn without_the_game(why: &str) -> String {
    why.replace("for now, the game begins, and", "for now, and")
}

/// So many processes came to a good end with pipelines made, and another one looked at all of them once more: that is a step of its own for the launcher,
/// whose bar never goes back within one.
static THROUGH: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// What the next process is told of how the one before it died, for its record (`native/`'s `render/record.rs`): the code, and how many were made, of how
/// many.
const BEFORE: &str = "XIAOHU_NATIVE_RECORD_BEFORE";

/// Runs the process that compiles to its end, and another one when it crashes ([`Runs`]). `look` hears what is new and says whether to go on (it is asked
/// again and again). How often it crashed, and whether nothing is missing then.
fn with_sheet(other: Command, amds: bool, look: &dyn Fn(Far) -> bool) -> (u32, Result<bool>) {
    let mut runs = Runs::default();
    let came = run(other, amds, look, &mut runs);
    (runs.restarts - runs.through, came)
}

fn run(mut other: Command, amds: bool, look: &dyn Fn(Far) -> bool, runs: &mut Runs) -> Result<bool> {
    let shared = Shared::new()?;
    // SAFETY: a handle of this process that says no more than whether it still runs; one started from here on can have it.
    let own = Handle(unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 1, std::process::id()) });
    if own.0.is_null() {
        return Err(std::io::Error::last_os_error()).context("a handle of this process");
    }
    other.env(SHARED, format!("{},{}", shared.memory.0 as usize, own.0 as usize));
    let mut start = move |before: Option<String>| {
        // (One behind a process that did not crash hears nothing of a crash before that.)
        match before {
            Some(how) => other.env(BEFORE, how),
            None => other.env_remove(BEFORE),
        };
        other.spawn().with_context(|| format!("starting {}, which makes the pipelines", super::PROGRAM))
    };
    let mut other = start(None)?;
    let (mut last, mut heard, mut stopped, mut hung) = (None, Instant::now(), None::<Instant>, false);
    let (mut looked, mut began) = (Instant::now(), Awake::now());
    let ended = loop {
        // (The PC slept: the other process did, too.)
        if looked.elapsed() > Duration::from_secs(10) {
            heard = Instant::now();
        }
        looked = Instant::now();
        if let Some(ended) = other.try_wait()? {
            if stopped.is_some() || hung || !crashed(ended, amds) {
                break ended;
            }
            let far = shared.far();
            let listed = shared.sheet().listed.load(Ordering::Acquire);
            let endless = amds && ended.code() == Some(NO_END as i32);
            let once_more = amds && ended.code() == Some(ONCE_MORE as i32);
            let enough = endless && runs.waited_enough(ended.code(), listed, far.made, began.elapsed());
            let goes_on = runs.again(far, listed, endless || once_more);
            if enough {
                look(runs.far(Far::default(), false));
                bail!(TOO_LONG);
            }
            if !goes_on {
                look(runs.far(far, false));
                bail!("the program that makes the pipelines crashed {} times, now with {ended}; it is not started again. Update the graphics driver and try again, or play with Classic", runs.crashes);
            }
            if once_more {
                runs.through += 1;
                if far.made > 0 {
                    THROUGH.fetch_add(1, Ordering::AcqRel);
                    (runs.made, runs.done, runs.shown) = (0, 0, Far::default());
                }
                println!("native         {} pipelines are made; another process goes on, so that the driver keeps them", far.made);
            } else if endless {
                println!("native         a pipeline takes this driver too long ({} of {} are made): it is made alone or left out, and the others go on", far.made, far.missing);
            } else {
                println!("native         the program that makes the pipelines crashed ({ended}) when it had made {} of {}; it goes on", far.made, far.missing);
            }
            shared.sheet().far.iter().for_each(|n| n.store(0, Ordering::Release));
            (last, heard, began) = (None, Instant::now(), Awake::now());
            let how = format!("{:x} {} {}", ended.code().unwrap_or(0), far.made, far.missing);
            other = start(Some(how).filter(|_| !once_more))?;
        }
        let far = shared.far();
        if last != Some(far) {
            (last, heard) = (Some(far), Instant::now());
        }
        if !look(runs.far(far, false)) && stopped.is_none() {
            shared.sheet().stop.store(1, Ordering::Release);
            stopped = Some(Instant::now());
        }
        hung |= far.missing == 0 && heard.elapsed() > SILENT;
        // (One that hangs inside the driver may not even end when it is ended: nobody waits for that.)
        if amds && heard.elapsed() > NOTHING_CAME {
            let _ = other.kill();
            bail!("nothing came of the program that makes the pipelines for {} minutes; the next start goes on there", NOTHING_CAME.as_secs() / 60);
        }
        if hung || stopped.is_some_and(|since| since.elapsed() > PATIENCE) {
            let _ = other.kill();
        }
        std::thread::sleep(LOOK);
    };
    look(runs.far(shared.far(), stopped.is_none()));
    for local in locals() {
        forget(&local, &shared.names());
    }
    if hung {
        bail!("nothing was heard of the program that makes the pipelines for {} s. Try again (what is made is kept), or play with Classic", SILENT.as_secs());
    }
    if !ended.success() && stopped.is_none() {
        bail!("the program that makes the pipelines ended with {ended}. Try again (what is made is kept), or play with Classic");
    }
    Ok(shared.sheet().whole.load(Ordering::Acquire) != 0)
}

#[cfg(test)]
mod tests {
    use super::super::tests::Scratch;
    use super::*;
    use std::cell::RefCell;

    fn job(at: &Path) -> Job {
        Job { program: at.join("native").join(super::super::PROGRAM), threads: "9".into(), log: None, card: "card one".into(), cache: at.join("cache"), faster_rays: false, leaner_objects: false, without_rays: false }
    }

    #[test]
    fn a_job_comes_through_the_command_line() {
        for (log, faster_rays, leaner_objects, without_rays) in [(None, true, false, false), (Some(PathBuf::from("C:/logs/a b.log")), false, true, true), (None, true, true, true)] {
            let job = Job { log, faster_rays, leaner_objects, without_rays, ..job(Path::new("C:/games")) };
            let given: Vec<_> = job.command("native-later").unwrap().get_args().skip(1).map(PathBuf::from).collect();
            assert_eq!(Job::read(&given).unwrap(), job);
        }
        assert!(Job::read(&[]).is_err());
    }

    #[test]
    fn done_is_for_this_card_and_these_files_and_an_empty_cache_is_not() {
        let at = Scratch::new("done");
        let (job, folder) = (job(&at.0), at.0.join("native"));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(at.0.join("cache/pipelines/pc")).unwrap();
        assert!(!job.has_list());
        std::fs::write(at.0.join("cache").join(LISTS[0]), b"VICPSOS1").unwrap();
        assert!(!job.has_list());
        std::fs::write(at.0.join("cache").join(LISTS[0]), b"VICPSOS1 and more").unwrap();
        assert!(job.has_list());
        std::fs::write(folder.join(DONE), format!("{} 17", name("card one", &folder))).unwrap();
        assert!(!job.is_done());
        // What is kept and its list, both with something in them: where one was deleted, the game's program empties the other.
        let [code, list] = KEPT.map(|file| at.0.join("cache").join(file));
        std::fs::write(&list, [1; 65]).unwrap();
        assert!(!job.is_done());
        std::fs::write(&code, [1; 64]).unwrap();
        assert!(!job.is_done());
        std::fs::write(&code, [1; 65]).unwrap();
        assert!(job.is_done());
        std::fs::write(&list, [1; 64]).unwrap();
        assert!(!job.is_done());
        std::fs::write(&list, [1; 200]).unwrap();
        assert!(job.is_done(), "a note from before");
        // They grew since. Shorter than they were: the game's program cut off what was not whole any more.
        job.is_all_made(&name("card one", &folder), 17).unwrap();
        assert!(job.is_done());
        std::fs::write(&list, [1; 300]).unwrap();
        assert!(job.is_done());
        std::fs::write(&list, [1; 199]).unwrap();
        assert!(!job.is_done());
        std::fs::write(&list, [1; 200]).unwrap();
        std::fs::remove_file(&code).unwrap();
        assert!(!job.is_done());
        std::fs::write(&code, [1; 65]).unwrap();
        std::fs::write(folder.join(DONE), "").unwrap();
        assert!(!job.is_done());
        job.is_all_made(&name("card one", &folder), 17).unwrap();
        // One the PC's memory ran out over in play is tried again before the next.
        std::fs::write(at.0.join("cache").join(BROKEN), "for a card\n05 for good: compute 5\n").unwrap();
        assert!(job.is_done());
        // So is one that 4.0.0 left out for good.
        std::fs::write(at.0.join("cache").join(BROKEN), "for a card\n05 for good: compute 5\n06 compute 6\n").unwrap();
        assert!(!job.is_done());
        std::fs::write(at.0.join("cache").join(BROKEN), "for a card\n05 for now: compute 5\n").unwrap();
        assert!(!job.is_done());
        std::fs::remove_file(at.0.join("cache").join(BROKEN)).unwrap();
        // A session that met a few more changes nothing; the first one, which met them all, does.
        std::fs::write(at.0.join("cache").join(LISTS[0]), vec![0; 100 << 10]).unwrap();
        assert!(job.is_done());
        std::fs::write(at.0.join("cache").join(LISTS[0]), vec![0; 1 << 20]).unwrap();
        assert!(!job.is_done());
        std::fs::write(at.0.join("cache").join(LISTS[0]), b"VICPSOS1 and more").unwrap();
        // With "Faster ray tracing on NVIDIA" or "Leaner drawing of objects on NVIDIA" other programs run, so it is looked again, once.
        assert!(job.is_done());
        let faster = Job { faster_rays: true, ..job.clone() };
        let leaner = Job { leaner_objects: true, ..job.clone() };
        let both = Job { faster_rays: true, leaner_objects: true, ..job.clone() };
        let rayless = Job { without_rays: true, ..job.clone() };
        assert!(!faster.is_done() && !leaner.is_done() && !both.is_done());
        faster.is_all_made(&faster.made_for(), 17).unwrap();
        assert!(faster.is_done() && !leaner.is_done() && !both.is_done() && !job.is_done());
        leaner.is_all_made(&leaner.made_for(), 17).unwrap();
        assert!(leaner.is_done() && !faster.is_done() && !both.is_done() && !job.is_done());
        both.is_all_made(&both.made_for(), 17).unwrap();
        assert!(both.is_done() && !faster.is_done() && !leaner.is_done() && !job.is_done());
        assert!(!rayless.is_done());
        rayless.is_all_made(&rayless.made_for(), 17).unwrap();
        assert!(rayless.is_done() && !faster.is_done() && !leaner.is_done() && !both.is_done() && !job.is_done());
        job.is_all_made(&job.made_for(), 17).unwrap();
        assert!(job.is_done());
        assert!(!Job { card: "card two".into(), ..job }.is_done());
        let before = name("card", &folder);
        assert_eq!(before, name("card", &folder));
        assert_ne!(before, name("card, driver 2", &folder));
        std::fs::write(folder.join("render.pack"), b"x").unwrap();
        let without = name("card", &folder);
        assert_ne!(before, without);
        std::fs::write(folder.join("render.more.pack"), b"x").unwrap();
        assert_ne!(without, name("card", &folder));
    }

    #[test]
    fn the_start_right_behind_a_setup_does_not_try_the_same_again() {
        let at = Scratch::new("looked");
        let job = job(&at.0);
        std::fs::create_dir_all(job.folder()).unwrap();
        assert_eq!(job.just_looked(), None);
        for why in ["", "too little memory"] {
            job.looked(why);
            assert_eq!((job.just_looked().as_deref(), job.just_looked()), (Some(why), None));
        }
        // Another card or driver, or a setup in between.
        job.looked("x");
        assert_eq!(Job { card: "card two".into(), ..job.clone() }.just_looked(), None);
        job.looked("x");
        forget_look(job.folder());
        assert_eq!(job.just_looked(), None);
    }

    #[test]
    fn where_nothing_can_be_kept_that_is_said() {
        let at = Scratch::new("no-cache");
        let job = job(&at.0);
        std::fs::write(at.0.join("cache"), b"a file where the folder should be").unwrap();
        assert!(job.no_room().is_some_and(|why| why.starts_with("nothing can be kept in")));
    }

    #[test]
    fn what_is_made_already_needs_no_room_again() {
        assert_eq!([0, 1 << 30, 3 << 30, 9 << 30].map(needs), [ROOM, 6 << 30, LEFT, LEFT]);
    }

    #[test]
    fn of_the_drivers_files_only_its_own_of_this_program_go() {
        let at = Scratch::new("forget");
        let names = [r"NVIDIA\DXCache\0002a93bb9674d31.nvph", r"NVIDIA\DXCache\settings.nvph", r"NVIDIA\DXCache\12.bin", r"D3DSCache\7f\a.dxcache-shm"].map(str::to_owned);
        for name in &names {
            std::fs::create_dir_all(at.0.join(name).parent().unwrap()).unwrap();
            std::fs::write(at.0.join(name), b"x").unwrap();
        }
        forget(&at.0, &names);
        assert_eq!(names.map(|name| at.0.join(name).exists()), [false, true, true, true]);
    }

    /// The other process of the test below: this test program once more, which does what the game's does with the page.
    #[test]
    fn stands_in_for_the_program_that_compiles() {
        let Ok(how) = std::env::var("XIAOHU_NATIVE_TEST_COMPILES") else { return };
        let handle = std::env::var(SHARED).unwrap().split_once(',').unwrap().0.parse::<usize>().unwrap();
        // SAFETY: the handle this process inherited, and a view of all of it.
        let sheet = unsafe { &*MapViewOfFile(handle as HANDLE, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, size_of::<Sheet>()).Value.cast::<Sheet>() };
        for made in 0..=4 {
            [100, 4, made, 40, made * 10].iter().zip(&sheet.far).for_each(|(n, to)| to.store(*n, Ordering::Release));
            std::thread::sleep(Duration::from_millis(500));
            if sheet.stop.load(Ordering::Acquire) != 0 {
                return;
            }
        }
        assert_ne!(how, "fails");
        if let Some(marks) = how.strip_prefix("crashes ") {
            // So many times, and each finds one pipeline out.
            let (times, folder) = marks.split_once(' ').unwrap();
            let before = std::fs::read_dir(folder).unwrap().count();
            if before < times.parse().unwrap() {
                std::fs::write(Path::new(folder).join(before.to_string()), b"").unwrap();
                sheet.listed.fetch_add(1, Ordering::Release);
                std::process::exit(0xc000_0005_u32 as i32);
            }
        }
        sheet.whole.store(1, Ordering::Release);
    }

    #[test]
    fn a_start_without_a_list_is_through_when_all_it_found_is_made() {
        let far = |looked, missing, made| Far { looked, missing, made, ..Far::default() };
        assert!(far(9, 9, 9).all_made() && far(9, 0, 0).all_made());
        // Broken off, or ended before it had looked.
        assert!(!far(9, 9, 8).all_made() && !far(0, 0, 0).all_made());
    }

    #[test]
    fn the_other_process_says_how_far_it_is_and_stops_when_asked() {
        let other = |how: &str| {
            let mut other = Command::new(std::env::current_exe().unwrap());
            other.args(["--exact", "native::prepare::tests::stands_in_for_the_program_that_compiles"]).env("XIAOHU_NATIVE_TEST_COMPILES", how);
            other.stdout(Stdio::null()).stderr(Stdio::null());
            other
        };
        let heard = RefCell::new(Vec::new());
        assert!(with_sheet(other("all"), false, &|far| (heard.borrow_mut().push(far), true).1).1.unwrap());
        assert_eq!(heard.borrow().last(), Some(&Far { looked: 100, missing: 4, made: 4, work: 40, done: 40 }));
        assert!(heard.borrow().iter().any(|far| far.made == 2));
        assert!(!with_sheet(other("all"), false, &|far| far.made < 1).1.unwrap());
        let (crashes, came) = with_sheet(other("fails"), false, &|_| true);
        assert!(crashes == 0 && came.is_err());
        // One that crashes is started again, and all of them count together; not when it was to stop.
        let at = Scratch::new("crashes");
        std::fs::create_dir_all(&at.0).unwrap();
        let how = format!("crashes 2 {}", at.0.display());
        heard.borrow_mut().clear();
        let (crashes, came) = with_sheet(other(&how), false, &|far| (heard.borrow_mut().push(far), true).1);
        assert_eq!((crashes, came.unwrap()), (2, true));
        assert_eq!(heard.borrow().last(), Some(&Far { looked: 100, missing: 12, made: 12, work: 120, done: 120 }));
        assert!(heard.borrow().is_sorted_by_key(|far| far.done), "it never goes back");
    }

    #[test]
    fn crashes_are_told_from_other_ends_and_have_a_limit() {
        use std::os::windows::process::ExitStatusExt;
        let ended = |code: u32| crashed(ExitStatus::from_raw(code), false);
        assert!([0xc000_0005, 0xc000_0409, 0xc000_00fd].into_iter().all(ended));
        // By us or the player, a console that was closed, the end of the session, an error of its own.
        assert!(![0, 1, 101, 0x4001_0004, 0xc000_013a, 0xc000_026b].into_iter().any(ended));
        // With AMD's compiler a process that ends for a warning, or gives up, crashed too.
        let of_amds = |code: u32| crashed(ExitStatus::from_raw(code), true);
        assert!([3, 0x8000_0003, 0x887a_0005, 0xc000_0005].into_iter().all(of_amds) && ![3, 0x8000_0003].into_iter().any(ended));
        assert!(![0, 1, 101, 0x4001_0004, 0xc000_013a, 0xc000_026b].into_iter().any(of_amds));
        // A driver that does not come back (as in `native/`'s `render/prepare_tests.rs`): what is found out does not use up the patience, and the time does.
        let minutes = |n: u64| Duration::from_secs(n * 60);
        let ends = |runs: &mut Runs, listed: u32, took: Duration| {
            let enough = runs.waited_enough(Some(NO_END as i32), listed, 1, took);
            assert!(runs.again(Far { looked: 9, missing: 9, made: 1, ..Far::default() }, listed, true));
            enough
        };
        let mut runs = Runs::default();
        assert_eq!([(0, 9), (1, 2), (1, 5), (2, 2)].map(|(listed, took)| ends(&mut runs, listed, minutes(took))), [false; 4], "two that hang are found, and it goes on");
        assert_eq!([2; 4].map(|listed| ends(&mut runs, listed, minutes(5))), [false, false, false, true], "nothing is found any more");
        let mut runs = Runs::default();
        assert_eq!((0..100u32).take_while(|n| !ends(&mut runs, n.div_ceil(2), minutes(if n % 2 == 0 { 5 } else { 2 }))).count(), 10, "one after another, for forty minutes");
        assert!([Some(1), None, Some(0xc000_0005_u32 as i32)].into_iter().all(|code| !runs.waited_enough(code, 0, 0, minutes(60))));
        // Three hangs without a find or progress must not trip the limit of three crashes before the fourth hang does; progress stays put while scanning.
        let mut runs = Runs::default();
        let seen = runs.far(Far { looked: 9, missing: 9, made: 4, work: 90, done: 40 }, false);
        let mut outcomes = Vec::new();
        for _ in 0..4 {
            let enough = runs.waited_enough(Some(NO_END as i32), 0, 0, minutes(5));
            let goes_on = runs.again(Far { looked: 9, missing: 9, made: 0, ..Far::default() }, 0, true);
            outcomes.push((enough, goes_on));
            assert_eq!(runs.far(Far { looked: 2, missing: 0, made: 0, work: 0, done: 0 }, false), seen);
        }
        assert_eq!(outcomes, [(false, true), (false, true), (false, true), (true, true)]);
        assert_eq!(runs.crashes, 0);
        // On tight memory a fruitless hang takes 10 minutes and counts in full toward the 40-minute cap.
        let mut runs = Runs::default();
        assert_eq!([minutes(10); 4].map(|took| runs.waited_enough(Some(NO_END as i32), 0, 0, took)), [false, false, false, true]);
        let made = |made| Far { looked: 9, missing: 9, made, ..Far::default() };
        // Nothing comes of it: a few times.
        let mut runs = Runs::default();
        assert_eq!([made(5), made(0), made(0), made(0)].map(|far| runs.again(far, 0, false)), [true, true, true, false]);
        // One pipeline after another is found, or something is made each time: longer, but not for ever.
        let mut runs = Runs::default();
        assert_eq!((1..100).take_while(|n| runs.again(made(0), n / 2, false)).count(), Runs::MOST as usize - 1);
        let mut runs = Runs::default();
        assert_eq!((1..100).take_while(|_| runs.again(made(1), 0, false)).count(), Runs::MOST as usize - 1);
    }

    #[test]
    fn compiled_pipelines_count_only_beyond_their_header() {
        let at = Scratch::new("compiled");
        let job = job(&at.0);
        std::fs::create_dir_all(at.0.join("cache/pipelines/pc")).unwrap();
        let [code, list] = KEPT.map(|file| at.0.join("cache").join(file));
        assert!(!job.has_compiled());
        std::fs::write(&code, [1; 64]).unwrap();
        std::fs::write(&list, [1; 65]).unwrap();
        assert!(!job.has_compiled());
        std::fs::write(&code, [1; 65]).unwrap();
        assert!(job.has_compiled());
    }

    #[test]
    fn the_pipelines_a_driver_crashes_on_are_named() {
        assert_eq!(broken("for a card\n05 compute 07\n"), [
            "native         1 pipelines are left out, because this driver's compiler crashes on them:",
            "native         left out: 05 compute 07",
        ]);
        assert!(broken("").len() == 1 && broken(&"x\n".repeat(100)).len() == 41);
    }

    #[test]
    fn the_next_start_has_the_one_in_the_background_stop() {
        let at = Scratch::new("later");
        let folder = at.0.clone();
        stop_later(&folder);
        let lock = held(&folder.join(LOCK)).unwrap();
        assert!(held(&folder.join(LOCK)).is_none());
        let stop = folder.join(STOP);
        let other = std::thread::spawn(move || {
            while !stop.exists() {
                std::thread::sleep(Duration::from_millis(20));
            }
            drop(lock);
        });
        stop_later(&folder);
        other.join().unwrap();
        assert!(held(&folder.join(LOCK)).is_some() && !folder.join(STOP).exists());
    }

    #[test]
    fn forms_watch_the_432_savings_switches() {
        for switch in ["XIAOHU_NATIVE_SAVINGS", "XIAOHU_NATIVE_FASTER_RAYLESS", "XIAOHU_NATIVE_SHORT_LEAVES", "XIAOHU_NATIVE_SKIP_HIDDEN_PLANTS"] {
            assert!(FORMS.contains(&switch), "{switch}");
        }
    }
}
