//! Everything compiled before play (`docs/PC_RENDER.md`, "Pipelines before play").
//!
//! What the driver makes of a pipeline is of use to that driver alone. So in a first start, with a new driver or with new programs, the game would
//! stand still at every first sight of something, for hours of play. As other games of the PC do, the start then has everything compiled that the
//! engine is known to create, and shows how far that is ([`waiting`]). Whoever does not want to wait goes on at once, and the next start goes on where
//! this one stopped.
//!
//! A process of its own does it ([`compile_everything`]), so that what the compiler takes and leaves behind is not the game's. It is this program once
//! more, from the same place: half of what is compiled Windows keeps for the program's path alone ([`driver`]), and says nowhere for what, so that is written
//! down here ([`Finished`]). The two processes share a [`Sheet`].
//!
//! Where there is no list of what the engine creates, what a program alone makes is compiled ([`alone`]): that is known from the pack.
//!
//! Whether something is missing takes two seconds to find out. So once nothing is, that is written down with all it depends on ([`Ready`]).
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Deref;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_TIMEOUT};
use windows::Win32::Graphics::Direct3D12::ID3D12Device;
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
};
use windows::Win32::System::Threading::{
    BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, GetPriorityClass, IDLE_PRIORITY_CLASS, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};

use xiaohu_native_core::Awake;

use super::record::said;
use super::ahead::{SingleTarget, Wanted, in_order};
use super::broken::{self, Broken, InHand};
use super::compiled::{self, NAMELESS, Name};
use super::desc::{Pipeline, Stage};
use super::driver::Place;
use super::filling;
use super::finished::Finished;
use super::pack::Pack;
use super::pipelines::{Missing, Pipelines, for_want_of_memory};
use super::start::{Places, broken as known_broken, folder, kept, known};
use super::{card, created, driver, trial, usual};
use crate::panels::waiting::{self, Wish};
use crate::system::{gone, log_beside, roomy};

/// So many threads do it (1: all of the processor's but two), and then the process ends.
const COMPILES: &str = "XIAOHU_NATIVE_PC_RENDER_COMPILE";
/// `0`: the start does not look whether something is missing. `later: <why>`: nor does it, for xiaohu-native.exe did just before; the starts after it that
/// the menu makes have that too, but for one that is to look ([`begins_again`]).
const LOOKS: &str = "XIAOHU_NATIVE_PC_RENDER_PREPARE";
/// For the process that compiles: handles of the sheet and of the game's process.
const SHARED: &str = "XIAOHU_NATIVE_SHARED";

/// With less to do than this there is no window: it would be gone before anybody had read it. (See [`Far::work`]; here that is four seconds.)
const SEEN: u32 = 60_000;
/// Nor when it takes no longer than this. (On a slow drive it may take longer only to find out what is missing.)
const LONG: Duration = Duration::from_secs(6);
/// Until it says how much there is to do, the other process gives a sign of life within this time, or it is taken for one that hangs.
const SILENT: Duration = Duration::from_secs(120);
/// What a pipeline costs whose programs the driver has just had, as [`Pipelines::work`] counts.
const AGAIN: u32 = 3;
/// And one of which the first half is kept: so many times less than the whole.
const REST: u32 = 6;
/// How often each process looks at what the other says, and how often the log says how far it is.
const LOOK: Duration = Duration::from_millis(50);
const SAID: Duration = Duration::from_secs(10);
/// How long the other process has to end what it has begun when nobody wants to wait any more. (A few pipelines take the driver seconds.)
const PATIENCE: Duration = Duration::from_secs(12);
/// How long the driver's own threads are waited for at the end.
const BETTERED: Duration = Duration::from_secs(30);
/// The same behind a pipeline that is made alone because it may be the one the driver crashes on.
const CALM: Duration = Duration::from_secs(5);
/// One pipeline the driver has been at for longer than this, by a clock that stands while the PC sleeps, it does not come back from; and the same of one
/// that is made alone. Twice that while the PC has no memory left: everything takes long then, but it does not go on for ever. (The longest that ever came
/// back took some fifteen seconds. Looked at with AMD's compiler alone.)
const ENDLESS: Duration = Duration::from_secs(5 * 60);
const ENDLESS_ALONE: Duration = Duration::from_secs(2 * 60);
/// So long nothing at all may come of a process that compiles with AMD's compiler, whatever it says: then nobody waits for it any more, not even for its end.
/// (A process that hangs inside the driver may not even end when it is ended. Longer than any of the times above.)
const NOTHING_CAME: Duration = Duration::from_secs(15 * 60);
/// How a process that compiles ends over that: as one that crashed, so another one goes on.
const NO_END: u32 = 0xc000_0194;
/// Why the game begins though that is not over.
const TOO_LONG: &str = "some pipelines take this driver too long. They are left out for now, the game begins, and the next start goes on there";
/// What the next process is told of how the one before it died, for its record ([`super::record`]).
const BEFORE: &str = "XIAOHU_NATIVE_RECORD_BEFORE";
/// When so many could not be written, there is no room on the disk, and the rest would be compiled for nothing.
const LOST: u64 = 64;
/// How a process that compiles ends when nothing is wrong and another one is to go on behind it, with AMD's compiler alone ([`Proof`]). (The two that start such
/// processes know it. To whoever does not it is a crash, after which another one goes on as well.)
const ONCE_MORE: u32 = 0x8000_0b5e;
/// When the driver refuses this many pipelines for want of memory without creating a single new one,
/// and Windows still has >= 4 GiB available, stop preparing cleanly (`XIAOHU_NATIVE_PREPARE_STOP_REFUSED=1`, off by default).
const REFUSED_ALL: u32 = 128;
/// Exit code (`E_OUTOFMEMORY`) returned when the driver refuses every new pipeline; not treated as a crash to retry.
const REFUSES: u32 = 0x8007_000e;
const STOP_REFUSED_SWITCH: &str = "XIAOHU_NATIVE_PREPARE_STOP_REFUSED";
const REFUSED_MSG: &str = "the driver refuses every new pipeline for want of memory, and Windows has enough of it: a clean installation of the driver and an empty shader cache have helped";

fn stop_refused_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on(STOP_REFUSED_SWITCH))
}

fn refused_for_memory(why: &str) -> bool {
    why.contains("0x8007000E")
}

fn refuses_all(refused: u32, has_new: bool, there: impl FnOnce() -> bool) -> bool {
    refused >= REFUSED_ALL && !has_new && there()
}
/// One that the driver should only have to give back, and that took it this long, was compiled.
const COMPILED: Duration = Duration::from_millis(40);

// ---- Whether there is anything to do -----------------------------------------------------------------------------------------------------

/// What says that nothing is missing: for which card, driver and Direct3D, programs and lists that was so.
struct Ready {
    folder: PathBuf,
    /// One for each path the program is started from ([`Place`]).
    file: PathBuf,
    of: Name,
}

impl Ready {
    /// (2 did not know which pipelines fade in a first start, 4 not all of them: [`super::ahead::in_order`]. 3 was also said where Windows kept nothing: [`super::finished`].
    /// 5 was also said where Windows' folder was not seen, without a look at what is finished: [`super::finished::known`].)
    const TAG: &[u8; 8] = b"HPCDONE6";

    /// `head`: names the card and what belongs to it ([`compiled::card`]). `files`: a file that is another one has another length or time.
    fn new(folder: &Path, program: &Path, head: &[u8], files: &[PathBuf]) -> Ready {
        Self::with_single(folder, program, head, files, SingleTarget::for_this_pc())
    }

    fn with_single(folder: &Path, program: &Path, head: &[u8], files: &[PathBuf], single: SingleTarget) -> Ready {
        let program = compiled::name(NAMELESS, program.to_string_lossy().to_lowercase().as_bytes());
        // (With a switch the other way other pipelines are wanted. Nothing with a card that has none of them.)
        let mut forms = super::nvidia::key();
        if super::renewed::sun_is_fast() {
            forms.extend_from_slice(b", the fast sun");
        }
        if super::renewed::wants_reads() {
            forms.extend_from_slice(b", the culling reads together");
        }
        if super::renewed::wants_leaf_pixels_fast() {
            forms.extend_from_slice(b", leaf pixels fast");
        }
        if super::renewed::wants_trunk_dry_fast() {
            forms.extend_from_slice(b", trunk dry fast");
        }
        if super::renewed::wants_trunk_far_wind_fast() {
            forms.extend_from_slice(b", trunk far wind fast");
        }
        if super::renewed::wants_leaf_far_wind_fast() {
            forms.extend_from_slice(b", leaf far wind fast");
        }
        match single {
            SingleTarget::None => {}
            SingleTarget::Drawn => forms.extend_from_slice(b", single target drawn"),
            SingleTarget::All => forms.extend_from_slice(b", single target all"),
        }
        let first = if forms.is_empty() { compiled::name(NAMELESS, head) } else { compiled::name(compiled::name(NAMELESS, head), &forms) };
        let first = compiled::name(first, &usual::key().to_le_bytes());
        let of = files.iter().fold(first, |of, file| {
            let is = std::fs::metadata(file).ok();
            let time = is.as_ref().and_then(|m| m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |t| t.as_nanos());
            compiled::name(compiled::name(of, &is.map_or(u64::MAX, |m| m.len()).to_le_bytes()), &time.to_le_bytes())
        });
        Ready { folder: folder.to_owned(), file: folder.join(format!("ready-{:016x}.bin", program as u64)), of }
    }

    /// How long the list of what is kept is now. (Without what it is a list of it says nothing: a scanner or somebody who tidies up may take that alone.)
    fn kept(&self) -> u64 {
        let [code, list] = [compiled::CODE, compiled::LIST].map(|file| std::fs::metadata(self.folder.join(file)).map_or(0, |m| m.len()));
        if code > compiled::HEAD as u64 { list } else { 0 }
    }

    /// (Somebody may have deleted what is kept: then the list is shorter than it was, or Windows' file is another one.)
    fn is(&self) -> bool {
        let have = std::fs::read(&self.file).unwrap_or_default();
        let have = have.strip_prefix(Self::TAG).and_then(|have| have.strip_prefix(&self.of.to_le_bytes()));
        let Some(([len, made, bytes], name)) = have.and_then(|have| have.split_first_chunk::<24>()).map(|(numbers, name)| {
            let [len, made, bytes] = [0, 8, 16].map(|at| u64::from_le_bytes(numbers[at..at + 8].try_into().expect("eight bytes")));
            ([len, made, bytes], String::from_utf8_lossy(name).into_owned())
        }) else {
            return false;
        };
        len > 0 && self.kept() >= len && (name.is_empty() || Place { name, made, bytes }.is_there())
    }

    /// `place`: where Windows keeps its half, if that is known.
    fn say(&self, place: Option<&Place>) -> std::io::Result<()> {
        let (name, made, bytes) = place.map_or(("", 0, 0), |p| (&*p.name, p.made, p.bytes));
        let numbers = [self.kept(), made, bytes].map(u64::to_le_bytes).concat();
        std::fs::write(&self.file, [&Self::TAG[..], &self.of.to_le_bytes(), &numbers, name.as_bytes()].concat())
    }

    fn no_longer(&self) {
        let _ = std::fs::remove_file(&self.file);
    }
}

/// For a start the player asked for in the menu: `look`: whether everything is there is looked at again; `clear`: and nothing of what was compiled
/// for this card stays.
pub(crate) const ANEW: &str = "XIAOHU_NATIVE_PC_RENDER_AGAIN";

/// Does what [`ANEW`] says, once: the starts after this one have it no more. Nobody else is at the files yet.
pub(crate) fn begins_again(places: &Places) {
    let Ok(what) = std::env::var(ANEW) else { return };
    // SAFETY: the start's thread; nobody of ours reads the environment beside it yet.
    unsafe { std::env::remove_var(ANEW) };
    let (Some(folder), what @ ("look" | "clear")) = (folder(places), what.trim()) else { return };
    if std::env::var(LOOKS).is_ok_and(|v| not_now(&v).is_some()) {
        // SAFETY: as above.
        unsafe { std::env::remove_var(LOOKS) };
    }
    // (What xiaohu-native.exe wrote down of it beside this program: if the player waits for nothing now, its next start has to look, too.)
    if let Some(note) = std::env::current_exe().ok().and_then(|own| Some(own.parent()?.join(DONE))) {
        let _ = std::fs::remove_file(note);
    }
    match gone_from(&folder, what == "clear") {
        Ok(n) => tracing::info!("PC renderer: the player wants the pipelines looked at again ({what}): {n} files are gone from {}", folder.display()),
        Err(why) => tracing::warn!("PC renderer: {}: {why}; what is kept stays", folder.display()),
    }
}

/// `apps/start`'s note that everything is made (its `native/prepare.rs` has the same name).
const DONE: &str = "prepared.txt";

/// Why xiaohu-native.exe, which has just looked, wants no other look in this start.
fn not_now(asked: &str) -> Option<&str> {
    asked.trim().strip_prefix("later:").map(str::trim)
}

/// Removes what says that nothing is missing, and with `all` what was compiled, the names of what is finished and of what the driver crashes on. The lists
/// of what to compile stay.
fn gone_from(folder: &Path, all: bool) -> std::io::Result<usize> {
    let ours = |name: &str| {
        let numbered = |of: &str| name.starts_with(of) && name.ends_with(".bin");
        numbered("ready-") || all && (numbered("finished-") || [compiled::CODE, compiled::LIST, broken::FILE, broken::HAND].contains(&name))
    };
    let mut n = 0;
    for file in std::fs::read_dir(folder)?.flatten().filter(|file| file.file_name().to_str().is_some_and(ours)) {
        std::fs::remove_file(file.path())?;
        n += 1;
    }
    Ok(n)
}

/// The next start looks whether everything is there, as if the player had asked for it in the menu ([`ANEW`]). What was compiled stays.
pub(super) fn looks_again(folder: &Path) -> std::io::Result<usize> {
    // (xiaohu-native.exe's note beside this program, as in [`begins_again`].)
    if let Some(note) = std::env::current_exe().ok().and_then(|own| Some(own.parent()?.join(DONE))) {
        let _ = std::fs::remove_file(note);
    }
    gone_from(folder, false)
}

/// How many threads compile before play; nought: all but two.
static THREADS: AtomicU32 = AtomicU32::new(0);

pub(crate) fn set_threads(n: u32) {
    THREADS.store(n, Relaxed);
}

// ---- Whether AMD's driver has kept what it compiled ----------------------------------------------------------------------------------------

/// So many of this process' pipelines took longer than [`COMPILED`].
static FRESH: AtomicU32 = AtomicU32::new(0);

/// AMD's driver writes what it has finished into files of its own behind everybody's back ([`driver::are_new`]). What it had not written goes with a
/// process that crashes or ends, but stands on our list as finished ([`Finished`]), and the game stands still for each: 2,835 were lost on an RX 9070 XT after its
/// compiler had crashed. So when all is compiled, another process has the driver make all of it once more. For what is there that is over in no time (111,419 in 6
/// seconds on an RX 7900 XT), and the rest is compiled. The file here says how often that was done.
///
/// And where the driver had no such files yet, a process that compiled for 14 minutes left nothing in those it made, three times of three; the next one wrote
/// from the first second on. Why is not known. So the first process only has them made.
///
/// (Our processes end at once, with all of their threads as they are, so each waits a little for the driver's writing first: [`driver::amds_are_written`].)
struct Proof {
    folder: PathBuf,
}

impl Proof {
    const FILE: &str = "driver-kept.txt";
    const OPENED: &str = "opened";
    /// Fewer than this are not worth it. And it is done so often: a driver that keeps nothing at all would compile everything each time.
    const MUCH: u32 = 1000;
    const TIMES: u32 = 1;

    /// `XIAOHU_NATIVE_RADEON_KEPT=0`: none. `has_starter`: somebody starts another process behind this one.
    fn of(folder: Option<&Path>, has_starter: bool) -> Option<Proof> {
        let wanted = has_starter && filling::amds_compiler() && crate::system::ram::on("XIAOHU_NATIVE_RADEON_KEPT");
        Some(Proof { folder: folder.filter(|_| wanted)?.to_owned() })
    }

    fn read(&self) -> String {
        std::fs::read_to_string(self.folder.join(Self::FILE)).unwrap_or_default()
    }

    /// Whether that could be done. (Else nobody may end for another process: it would go round for ever.)
    fn write(&self, what: &str) -> bool {
        std::fs::write(self.folder.join(Self::FILE), what).is_ok()
    }

    /// The driver's files have been made by this process, if they are `new` ([`driver::are_new`]). Whether it is to end now for the one that writes into them.
    /// (Only where nothing is counted yet. With a driver that keeps nothing its files stay empty: after a count this would begin everything anew, for ever.)
    fn only_opens(&self, new: bool) -> bool {
        new && self.read().is_empty() && self.write(Self::OPENED)
    }

    /// So many are to be made.
    fn begins(&self, missing: u32) {
        if missing >= Self::MUCH && self.read().parse::<u32>().is_err() {
            self.write("0");
        }
    }

    /// All is made. Whether another process is to have all of it made once more: then nothing is on the list of what is finished any more, which is the file
    /// `finished`.
    fn wants_another(&self, finished: Option<&Path>) -> bool {
        // (With [`Self::OPENED`] or nothing there: too few for it.)
        let wants = self.read().parse::<u32>().is_ok_and(|times| times < Self::TIMES)
            && finished.is_some_and(|finished| self.write(&Self::TIMES.to_string()) && std::fs::remove_file(finished).is_ok());
        if !wants {
            let _ = std::fs::remove_file(self.folder.join(Self::FILE));
        }
        wants
    }
}

// ---- What the two processes tell each other ----------------------------------------------------------------------------------------------

/// How far it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Far {
    /// So many of those the engine creates have been looked at, to find out what is missing.
    looked: u32,
    /// So many pipelines have to be compiled, and so many of them are.
    missing: u32,
    made: u32,
    /// The same by what they cost ([`Pipelines::work`]): half of them take the driver a few seconds, and one alone may take it fifteen.
    work: u32,
    done: u32,
}

/// (Noughts at first.)
#[repr(C)]
struct Sheet {
    /// [`Far`], in its order.
    far: [AtomicU32; 5],
    /// The game wants to begin now.
    stop: AtomicU32,
    /// Everything is kept that can be.
    whole: AtomicU32,
    /// The files the driver and Windows keep something of it in: so many bytes, a line for each.
    len: AtomicU32,
    text: [AtomicU8; 16 << 10],
    /// So many pipelines were found that the driver's compiler crashes on, by all processes that had this sheet.
    listed: AtomicU32,
    /// What each thread compiles. It is read by the next process when this one crashed.
    hand: InHand,
}
/// (`apps/start` has the same number.)
const _: () = assert!(size_of::<Sheet>() == 31_784);

impl Sheet {
    fn is(&self, far: Far) {
        let Far { looked, missing, made, work, done } = far;
        self.far.iter().zip([looked, missing, made, work, done]).for_each(|(to, n)| to.store(n, Release));
    }

    fn far(&self) -> Far {
        let [looked, missing, made, work, done] = std::array::from_fn(|i| self.far[i].load(Acquire));
        Far { looked, missing, made, work, done }
    }

    /// (As many of them as there is room for.)
    fn write(&self, names: &[String]) {
        let mut len = 0;
        for name in names.iter().map(|n| format!("{n}\n")) {
            let Some(room) = self.text.get(len..len + name.len()) else { break };
            room.iter().zip(name.bytes()).for_each(|(to, byte)| to.store(byte, Relaxed));
            len += name.len();
        }
        self.len.store(len as u32, Release);
    }

    fn names(&self) -> Vec<String> {
        let len = (self.len.load(Acquire) as usize).min(self.text.len());
        let text: Vec<u8> = self.text[..len].iter().map(|b| b.load(Relaxed)).collect();
        String::from_utf8_lossy(&text).lines().map(str::to_owned).collect()
    }
}

/// A handle that goes with its owner.
struct Owned(HANDLE);
// SAFETY: a number for something of Windows' that any thread may use.
unsafe impl Send for Owned {}
// SAFETY: as above.
unsafe impl Sync for Owned {}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: ours, once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

impl Owned {
    /// Its number, for a process that inherits it.
    fn number(&self) -> usize {
        self.0.0 as usize
    }
}

/// The sheet in this process, for as long as this lives.
struct Shared {
    memory: Owned,
    at: *const Sheet,
}
// SAFETY: a view of memory that is all atomics.
unsafe impl Send for Shared {}
// SAFETY: as above.
unsafe impl Sync for Shared {}

impl Shared {
    /// A new one. A process started from here on can have it, too.
    fn new() -> Result<Shared, String> {
        let inherited = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, bInheritHandle: true.into(), ..Default::default() };
        // SAFETY: a plain creation: memory without a file or a name.
        let memory = unsafe { CreateFileMappingW(INVALID_HANDLE_VALUE, Some(&inherited), PAGE_READWRITE, 0, size_of::<Sheet>() as u32, None) };
        Self::of(Owned(memory.map_err(|e| format!("memory for two processes: {e}"))?))
    }

    fn of(memory: Owned) -> Result<Shared, String> {
        // SAFETY: a view of all of it.
        let at = unsafe { MapViewOfFile(memory.0, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, size_of::<Sheet>()) }.Value;
        if at.is_null() {
            return Err(format!("memory of two processes: {}", windows::core::Error::from_thread()));
        }
        Ok(Shared { memory, at: at.cast() })
    }
}

impl Deref for Shared {
    type Target = Sheet;

    fn deref(&self) -> &Sheet {
        // SAFETY: a view as large as a sheet, there as long as this; whatever its bytes are, they are one.
        unsafe { &*self.at }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        // SAFETY: the view made in `of`, once.
        let _ = unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.at.cast_mut().cast() }) };
    }
}

// ---- The game's side ---------------------------------------------------------------------------------------------------------------------

/// Before the game begins: has everything compiled that is missing for this card, its driver and these programs. Whatever comes of it, the game can
/// begin behind this; what is not kept is compiled when it is first drawn with.
pub(super) fn before_play(device: &ID3D12Device, places: &Places) {
    let Some(folder) = folder(places) else { return };
    // (Why there is no card to name is said where what is kept is opened.)
    let Ok(head) = compiled::card(device) else { return };
    super::finished::game_in(&folder, &head);
    let asked = std::env::var(LOOKS).unwrap_or_default();
    if asked.trim() == "0" {
        tracing::info!("PC renderer: whether pipelines are missing is not looked at before play ({LOOKS}=0)");
        return;
    }
    if let Some(why) = not_now(&asked) {
        // (With a Radeon: the starter looked, and cannot see what AMD's driver has lost of it since. Then its next start looks again.)
        super::amds_files::before_play(&folder, &head, false);
        tracing::info!("PC renderer: pipelines that are missing are not made before play: {why}");
        return;
    }
    let Ok(program) = std::env::current_exe() else { return };
    let ready = Ready::new(&folder, &program, &head, &depends(places));
    let is = ready.is();
    // (With a Radeon: what counts as made is of no use where AMD's driver has lost its own files of it.)
    let lost = super::amds_files::before_play(&folder, &head, is);
    if is && !lost && !broken::tries_some(&folder) {
        return;
    }
    if !roomy(&folder) {
        tracing::warn!("PC renderer: whether pipelines are missing is not looked at: there is too little room for them in {}", folder.display());
        return;
    }
    ready.no_longer();
    let (began, mut speed) = (Instant::now(), Speed::default());
    let (mut tried, mut shown, mut said, mut last) = (false, false, false, Far::default());
    let mut look = |far: Far| {
        last = far;
        if !tried && (far.work >= SEEN || began.elapsed() >= LONG) {
            tried = true;
            shown = waiting::open();
        }
        if !said && far.missing > 0 {
            said = true;
            let n = far.missing;
            tracing::info!("PC renderer: {n} of the engine's pipelines are not finished for this driver, these programs and this place: that is done before play");
        }
        if !shown {
            return true;
        }
        waiting::at(far.done as f32 / far.work.max(1) as f32, speed.left(Instant::now(), far));
        let wish = waiting::wish();
        // (What the other process has begun may take some more seconds.)
        match wish {
            Wish::Wait => {}
            Wish::GoOn => waiting::begins(),
            Wish::End => waiting::over(),
        }
        wish == Wish::Wait
    };
    let mut other = Command::new(&program);
    // (`1` is what the other process calls all but two.)
    let threads = match THREADS.load(Relaxed) {
        0 => "1".to_owned(),
        1 => "one".to_owned(),
        n => n.to_string(),
    };
    other.env(COMPILES, threads).envs(card::chosen().map(|which| (card::CHOSEN_BY, which)));
    let came = by_another(other, &mut look);
    let (Far { looked, missing, made, work, done }, minutes) = (last, began.elapsed().as_secs_f64() / 60.0);
    match came {
        Ok((true, names)) => {
            tracing::info!("PC renderer: everything is compiled before play: {missing} pipelines, {minutes:.1} minutes");
            if let Err(why) = ready.say(Place::among(&names).as_ref()) {
                tracing::warn!("PC renderer: {}: {why}; the next start looks again", folder.display());
            }
        }
        Ok(_) if missing == 0 => {
            tracing::info!("PC renderer: {looked} pipelines were looked at in {minutes:.1} minutes, and nobody waited for the rest; the next start looks again");
        }
        Ok(_) => {
            let part = f64::from(done) / f64::from(work.max(1)) * 100.0;
            tracing::info!(
                "PC renderer: {made} of {missing} pipelines ({part:.0} % of the work) are compiled before play, {minutes:.1} minutes; the next start goes \
                 on there"
            );
        }
        Err(why) => tracing::warn!(why, "PC renderer: pipelines are not compiled before play"),
    }
    if shown && waiting::wish() == Wish::End {
        tracing::info!("the player closed the window before the game had begun");
        gone(0);
    }
    // (It goes when the game's own window is there.)
    waiting::begins();
}

/// What the names of kept pipelines come from: the programs, and the lists that do not grow while the game runs. (This PC's own is looked at beside
/// the game: [`Programs::keep`](super::programs::Programs::keep).)
fn depends(places: &Places) -> Vec<PathBuf> {
    let own = own_list(places);
    // (Named only where it is: nobody without mods looks through everything again for it.)
    let more = Some(places.more()).filter(|more| more.is_file());
    std::iter::once(places.programs.clone()).chain(more).chain(known(places).into_iter().filter(|list| *list != own)).collect()
}

/// This PC's own list ([`super::met`]).
pub(super) fn own_list(places: &Places) -> PathBuf {
    places.pipelines.join("pc").join(super::met::PIPELINES)
}

/// The processes that compile, one after another: when one crashes, the next goes on, and how far they are counts for all of them together.
#[derive(Default)]
struct Runs {
    crashes: u32,
    /// Crashes and ends over a pipeline the driver does not come back from.
    restarts: u32,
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
    /// With more crashes than this it is the driver or the PC, and not some pipelines. (One pipeline takes up to three: among others, and twice alone.)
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
/// the 3 a library ends the process with that gives up.)
fn crashed(ended: ExitStatus, amds: bool) -> bool {
    const FROM_OUTSIDE: [u32; 4] = [0xc000_013a, 0xc000_0142, 0xc000_026b, REFUSES];
    let is = |code: u32| code >> 30 == 3 || amds && (code >> 30 == 2 || code == 3);
    ended.code().is_some_and(|code| is(code as u32) && !FROM_OUTSIDE.contains(&(code as u32)))
}

/// Has another process compile ([`compile_everything`]), and one more when that crashes ([`Runs`]). `look` gets how far it is, again and again, and says
/// whether to go on. Then whether everything is finished that can be, and the files the driver and Windows have of it.
fn by_another(mut other: Command, look: &mut dyn FnMut(Far) -> bool) -> Result<(bool, Vec<String>), String> {
    let sheet = Shared::new()?;
    // SAFETY: a handle of this process that says no more than whether it still runs; one started from here on can have it.
    let own = Owned(unsafe { OpenProcess(PROCESS_SYNCHRONIZE, true, std::process::id()) }.map_err(|e| format!("a handle of this process: {e}"))?);
    other.env(SHARED, format!("{},{}", sheet.memory.number(), own.number())).creation_flags(BELOW_NORMAL_PRIORITY_CLASS.0);
    let amds = filling::amds_compiler();
    let mut start = move |before: Option<&str>| {
        match log_beside("pipelines") {
            Some(log) => other.env("XIAOHU_NATIVE_LOG_FILE", log),
            None => other.env_remove("XIAOHU_NATIVE_LOG_FILE"),
        };
        // (One behind a process that did not crash hears nothing of a crash before that.)
        match before {
            Some(how) => other.env(BEFORE, how),
            None => other.env_remove(BEFORE),
        };
        other.spawn().map_err(|e| format!("another process: {e}"))
    };
    let mut other = start(None)?;
    let ((mut heard, mut last), mut stopped, mut runs, mut hung) = ((Awake::now(), Far::default()), None::<Awake>, Runs::default(), false);
    let mut began = Awake::now();
    let ended = loop {
        match other.try_wait() {
            Ok(None) => {}
            Ok(Some(ended)) if stopped.is_none() && !hung && crashed(ended, amds) => {
                let far = sheet.far();
                let code = ended.code().unwrap_or(0) as u32;
                let listed = sheet.listed.load(Acquire);
                let endless = amds && ended.code() == Some(NO_END as i32);
                let once_more = amds && code == ONCE_MORE;
                let enough = endless && runs.waited_enough(ended.code(), listed, far.made, began.elapsed());
                let goes_on = runs.again(far, listed, endless || once_more);
                if enough {
                    look(runs.far(Far::default(), false));
                    super::record::line("setup", super::record::crashed(code, far.made, far.missing));
                    return Err(TOO_LONG.to_owned());
                }
                if !goes_on {
                    tracing::warn!("PC renderer: the process that compiles crashed {} times, now with {ended}; it is not started again", runs.crashes);
                    // (The game's own record says it then.)
                    super::record::line("setup", super::record::crashed(code, far.made, far.missing));
                    break ended;
                }
                if once_more {
                    tracing::info!("PC renderer: the process that compiles is through with {}; another one goes on behind it, for the driver's files", far.made);
                } else {
                    tracing::warn!("PC renderer: the process that compiles crashed ({ended}) when it had made {} of {}; another one goes on", far.made, far.missing);
                }
                sheet.is(Far::default());
                (heard, last, began) = (Awake::now(), Far::default(), Awake::now());
                let how = super::record::to_tell(code, far.made, far.missing);
                other = start(Some(&*how).filter(|_| !once_more))?;
            }
            Ok(Some(ended)) => break ended,
            Err(e) => {
                let _ = other.kill();
                return Err(format!("the process that compiles: {e}"));
            }
        }
        let far = sheet.far();
        if far != last {
            (heard, last) = (Awake::now(), far);
        }
        if !look(runs.far(far, false)) && stopped.is_none() {
            sheet.stop.store(1, Release);
            stopped = Some(Awake::now());
        }
        // (Later on one pipeline alone may take a slow processor longer than that, and there is a window to say so.)
        hung |= far.missing == 0 && heard.elapsed() > SILENT;
        if amds && heard.elapsed() > NOTHING_CAME {
            let _ = other.kill();
            super::record::line("setup", said!("hung, {} of {} made", far.made, far.missing));
            return Err(format!("nothing came of the process that compiles for {} minutes; the next start goes on there", NOTHING_CAME.as_secs() / 60));
        }
        if hung || stopped.is_some_and(|since| since.elapsed() > PATIENCE) {
            let _ = other.kill();
        }
        std::thread::sleep(LOOK);
    };
    look(runs.far(sheet.far(), stopped.is_none()));
    if hung {
        super::record::line("setup", said!("hung, nothing was heard of it for {} s", SILENT.as_secs()));
    }
    let names = sheet.names();
    let freed = driver::forget(&names);
    if freed > 0 {
        tracing::info!("PC renderer: {} MiB that the driver had kept of the same are deleted", freed >> 20);
    }
    match (sheet.whole.load(Acquire) != 0, ended.success() || stopped.is_some()) {
        (whole, true) => Ok((whole, names)),
        (_, false) if ended.code() == Some(REFUSES as i32) => Err(REFUSED_MSG.to_owned()),
        (_, false) => Err(format!("the process that compiles ended with {ended}")),
    }
}

/// How fast it goes, by the last half minute.
#[derive(Default)]
struct Speed(VecDeque<(Instant, u32)>);

impl Speed {
    /// How long the rest takes; nothing: that is not known yet.
    fn left(&mut self, now: Instant, Far { done, work, .. }: Far) -> Option<Duration> {
        const BACK: Duration = Duration::from_secs(30);
        const FIRST: Duration = Duration::from_secs(5);
        if self.0.back().is_none_or(|(then, _)| now - *then >= Duration::from_secs(1)) {
            self.0.push_back((now, done));
        }
        while self.0.get(1).is_some_and(|(then, _)| now - *then >= BACK) {
            self.0.pop_front();
        }
        let &(then, was) = self.0.front()?;
        let (time, made) = (now - then, done.saturating_sub(was));
        (time >= FIRST && made > 0).then(|| time.mul_f64(f64::from(work.saturating_sub(done)) / f64::from(made)))
    }
}

// ---- The other process -------------------------------------------------------------------------------------------------------------------

/// Whether this process only compiles, and on how many threads.
pub fn only_compiles() -> Option<usize> {
    let threads = std::env::var(COMPILES).ok()?;
    if threads.trim() == "one" {
        return Some(1);
    }
    match threads.trim().parse().ok()? {
        0 => None,
        1 => Some(xiaohu_native_core::processors::usable().saturating_sub(2).max(1)),
        n => Some(n),
    }
}

/// The game that started this process.
struct ByGame {
    sheet: Shared,
    process: Owned,
}

impl ByGame {
    /// (Without one somebody started the step by hand.)
    fn handed() -> Option<ByGame> {
        let of = std::env::var(SHARED).ok()?;
        let (sheet, process) = of.split_once(',')?;
        let [sheet, process] = [sheet, process].map(|n| n.parse::<usize>().ok().map(|n| Owned(HANDLE(n as *mut _))));
        Some(ByGame { sheet: Shared::of(sheet?).inspect_err(|why| tracing::warn!(why, "nobody hears how far it is")).ok()?, process: process? })
    }

    /// Tells it how far it is. Whether it wants more. (If it is gone, so is this process.)
    fn goes_on(&self, far: Far) -> bool {
        self.sheet.is(far);
        super::record::far(far.looked, far.made, far.missing);
        // SAFETY: a handle that is ours.
        if unsafe { WaitForSingleObject(self.process.0, 0) } != WAIT_TIMEOUT {
            tracing::info!("the game that wanted this is gone");
            gone(0);
        }
        self.sheet.stop.load(Acquire) == 0
    }
}

/// Compiles everything that is missing. This is all such a process does; behind [`super::card`].
pub fn compile_everything(places: &Places, threads: usize) -> Result<(), String> {
    let game = ByGame::handed().map(Arc::new);
    let of = game.clone();
    filling::watch(move |now| {
        if let Some(game) = &of {
            game.sheet.hand.blames(!filling::is_not_its_fault(now));
        }
        now.is_too_much()
    });
    let card::Card { device, graphics, .. } = card::get().ok_or("PC renderer: there is no device")?;
    // (`1`: nobody chose a number.)
    let threads = if std::env::var(COMPILES).is_ok_and(|n| n.trim() == "1") { filling::threads(threads) } else { threads };
    tracing::info!("PC renderer: {threads} threads compile; {}", filling::line());
    let (compiled, _, mut drawn) = kept(device, graphics, folder(places).as_deref());
    let compiled = compiled.filter(compiled::Compiled::keeps).ok_or("PC renderer: pipelines cannot be kept")?;
    let finished = finished(device, folder(places).as_deref());
    // (The driver was woken for that.)
    let proof = Proof::of(folder(places).as_deref(), game.is_some());
    if proof.as_ref().is_some_and(|proof| proof.only_opens(driver::are_new())) {
        tracing::info!("PC renderer: the driver had no files for finished code yet: this process had them made and ends, and the next one compiles");
        gone(ONCE_MORE);
    }
    let pack = Pack::open(&places.programs)?.with_others(std::env::var_os("XIAOHU_NATIVE_PC_RENDER_SWAP").map(Into::into)).with_more(&places.more());
    // (On a PC with little memory what is read ahead only pushes out what others need.)
    if !crate::system::ram::is_careful() || crate::system::ram::now().is_some_and(|ram| ram.free.min(ram.promise) >= 6 << 30) {
        pack.read_ahead();
    }
    let pack = Arc::new(pack);
    // (Without somebody who starts the next process, one that is to be tried alone would only end this one.)
    let broken = known_broken(device, folder(places).as_deref()).map(|broken| if game.is_some() { broken.trying() } else { broken });
    let pipelines = Pipelines::with(device, pack.clone(), 0, Some(compiled))?.finishing(finished).without(broken);
    if let Some(over) = trial::asked(&pipelines, &drawn, &known(places), threads) {
        return over;
    }
    // (So these are compiled before the many thousands nobody was seen to draw with, for whoever does not wait for all; and where there is no list yet.)
    let usual = usual::wanted(&drawn);
    drawn.extend(usual);
    let (whole, files) = work(pipelines, &pack, &known(places), drawn, threads, game.as_deref(), proof.as_ref())?;
    // (So that the game does not have the same looked through once more, by one more process, when `xiaohu-native.exe` had it done.)
    if whole
        && let (Some(folder), Ok(head), Ok(program)) = (folder(places), compiled::card(device), std::env::current_exe())
        && let Err(why) = Ready::new(&folder, &program, &head, &depends(places)).say(Place::among(&files).as_ref())
    {
        tracing::warn!("PC renderer: {}: {why}; the next start looks again", folder.display());
    }
    // (With a Radeon: what AMD's driver has of it now is what a later start is held against.)
    if whole && let (Some(folder), Ok(head)) = (folder(places), compiled::card(device)) {
        super::amds_files::made(&folder, &head);
    }
    Ok(())
}

/// What Windows has finished of what is kept in `folder`, for this program.
fn finished(device: &ID3D12Device, folder: Option<&Path>) -> Option<Finished> {
    let folder = folder?;
    // (It is opened when something is compiled.)
    driver::wake(device).inspect_err(|why| tracing::warn!(why, "PC renderer: the driver's compiler")).ok()?;
    let seen = Place::among(&driver::files());
    // (With a Radeon: the game found AMD's own files of it gone, so no name promises anything.)
    if let Ok(head) = compiled::card(device) {
        super::amds_files::before_names(folder, &head);
    }
    let opened = compiled::card(device).and_then(|head| super::finished::known(folder, &head, seen).map_err(|e| e.to_string()));
    opened.inspect_err(|why| tracing::warn!(why, "PC renderer: what is finished cannot be written down")).ok()
}

/// Whether everything is compiled now, and the files the driver and Windows have something of it in. (If `proof` wants another process, this one ends here.)
fn work(
    pipelines: Pipelines,
    pack: &Pack,
    lists: &[PathBuf],
    drawn: Vec<Wanted>,
    threads: usize,
    game: Option<&ByGame>,
    proof: Option<&Proof>,
) -> Result<(bool, Vec<String>), String> {
    let hand = game.map(|g| &g.sheet.hand);
    let suspects = game.map_or_else(HashMap::new, |g| after_a_crash(&pipelines, &g.sheet));
    // (Without somebody who starts the next process nothing would come of an end.)
    let watched = game.filter(|_| filling::amds_compiler() && !in_the_background()).map(|g| (g, Mutex::new(AtWork::default())));
    let begun = std::cell::Cell::new(false);
    let compiled_any = std::cell::Cell::new(false);
    let look = |far: Far| {
        if far.missing > 0 {
            compiled_any.set(true);
            if let Some(proof) = proof.filter(|_| !begun.replace(true)) {
                proof.begins(far.missing);
            }
        }
        if let Some((game, at_work)) = &watched {
            ends_over_an_endless_one(pipelines.broken(), &game.sheet, &mut lock(at_work));
        }
        game.is_none_or(|g| g.goes_on(far))
    };
    let (said, whole) = all(&pipelines, pack, lists, drawn, threads, hand, &suspects, &look)?;
    // (While they are open.)
    let files = driver::files();
    // Behind this all of it is on disk.
    drop(pipelines);
    if proof.is_some() && begun.get() {
        driver::amds_are_written();
    }
    // Optional process I/O settle (`XIAOHU_NATIVE_CACHE_SETTLE=1`, off by default): lets Windows' D3DSCache
    // SQLite WAL and driver cache threads flush before this helper process terminates.
    if compiled_any.get() && xiaohu_native_core::switch::on("XIAOHU_NATIVE_CACHE_SETTLE") {
        let cap = if whole { Duration::from_secs(180) } else { Duration::from_secs(7) };
        let (flushed, took) = driver::io_settle(cap);
        tracing::info!(
            "PC renderer: waited {:.1} s for driver cache I/O to settle ({} KiB written; XIAOHU_NATIVE_CACHE_SETTLE=1)",
            took.as_secs_f64(),
            flushed >> 10
        );
    }
    let another = whole
        && proof.is_some_and(|proof| {
            let finished = Place::among(&files).map(|place| Finished::file(&proof.folder, &place));
            proof.wants_another(finished.as_deref())
        });
    if let Some(game) = game {
        game.sheet.write(&files);
        game.sheet.whole.store((whole && !another).into(), Release);
    }
    tracing::info!("PC renderer: the driver and Windows have something of it in: {}", files.join("; "));
    let end = if whole { "every pipeline is compiled and there is nothing else to do" } else { "not every pipeline is compiled" };
    tracing::info!("PC renderer: {end}: {said}");
    if proof.is_none() {
        super::record::line("setup", said!("{}", end));
    } else {
        super::record::line("setup", said!("{}; {} of them took the driver 40 ms or longer", end, FRESH.load(Relaxed)));
        let next = if another { "; whether the driver has kept them another process finds out" } else { "" };
        tracing::info!("PC renderer: {} of them this driver had to compile just now{next}", FRESH.load(Relaxed));
    }
    if another {
        gone(ONCE_MORE);
    }
    Ok((whole, files))
}

/// What the process before this one left when it crashed: the pipeline it crashed on alone goes on the list, first for now, and for good when it does so
/// once more; those it had in hand are to be made alone.
fn after_a_crash(pipelines: &Pipelines, sheet: &Sheet) -> HashMap<Name, usize> {
    let mut suspects = who_it_was(pipelines.broken(), sheet, filling::is_tight(), filling::amds_compiler());
    let aside = sheet.hand.aside();
    if !aside.is_empty() {
        tracing::warn!("PC renderer: {} pipelines are not made now: the PC had no memory left when each was made alone. The next start tries them again", aside.len());
    }
    // (Those the PC's memory ran out over in play or that were in hand when the game died, those that crashed once alone, and those of a list from before.)
    for (name, of) in pipelines.broken().map(Broken::for_now).unwrap_or_default() {
        if !suspects.contains_key(&name)
            && !aside.contains(&name)
            && let Some(at) = sheet.hand.begins(name, &of)
        {
            tracing::info!("PC renderer: this pipeline was left out for now, and may not have been to blame; it is made alone now: {name:032x} {of}");
            suspects.insert(name, at);
        }
    }
    suspects
}

/// The first part of that: `tight`: the PC has hardly any memory left; `amds`: the compiler is AMD's, and what was left out for now and crashes again is so
/// for good. (Else a PC with little memory would try the same at every start.)
fn who_it_was(broken: Option<&Broken>, sheet: &Sheet, tight: bool, amds: bool) -> HashMap<Name, usize> {
    // (A compiler that finds no memory crashes within milliseconds, before anybody looked: if there is none now either, that was why. And who is left
    // aside is found out as well: the processes that compile get on.)
    if tight {
        sheet.hand.blames(false);
    }
    for (name, of) in sheet.hand.not_blamed() {
        // (A crash in play takes the game with it. So this one is left out there, and before the play after that it is tried again.)
        let again = amds && broken.is_some_and(|broken| broken.was_tried(name));
        let how = if again { "for the second time, so it is left out from now on" } else { "so it is left out for now, and the next start tries it again" };
        tracing::warn!("PC renderer: the process that compiled crashed on this pipeline when the PC had hardly any memory left, {how}: {name:032x} {of}");
        // (One that is on the list for good stays there.)
        if let Some(broken) = broken.filter(|broken| !broken.has(name)) {
            if again { broken.add(name, &of) } else { broken.add_for_now(name, &of) };
        }
        sheet.listed.fetch_add(1, Release);
    }
    let suspects = sheet.hand.left(&mut |name, of| {
        // (One it never came back from is there already, and says so.)
        let broken = broken.filter(|broken| !broken.has(name));
        // (A compiler that found no memory gave all of it back when it crashed: that there is enough now says little of then.)
        if filling::is_fair() && broken.is_some_and(|broken| !broken.crashed_alone(name, of)) {
            tracing::warn!("PC renderer: the driver's compiler crashed on this pipeline, or took too much memory, when it was made alone; it is made alone once more: {name:032x} {of}");
        } else {
            tracing::warn!("PC renderer: the driver's compiler crashed on this pipeline again, or took too much memory, when it was made alone, so it is left out from now on: {name:032x} {of}");
            if let Some(broken) = broken.filter(|_| !filling::is_fair()) {
                broken.add(name, of);
            }
        }
        sheet.listed.fetch_add(1, Release);
    });
    if !suspects.is_empty() {
        tracing::warn!("PC renderer: the process that compiled before crashed; {} pipelines that were in hand then are made first, one at a time:", suspects.len());
        suspects.iter().for_each(|(name, &at)| tracing::warn!("PC renderer: was in hand: {name:032x} {}", sheet.hand.called(at)));
    }
    suspects
}

/// Compiles every pipeline the engine is known to create (`lists`: [`created`]; one that is not there is passed over) that is not kept on disk yet.
/// It can be broken off at any time: what is written stays. `look` gets how far it is, again and again, and says whether to go on. What came of it, in
/// words, and whether nothing is missing now. (Without a list nobody knows that: [`alone`].) `hand`: where it says what each thread compiles; `suspects`: what
/// goes first, one at a time, with its places there ([`after_a_crash`]).
#[allow(clippy::too_many_arguments)]
fn all(
    pipelines: &Pipelines,
    pack: &Pack,
    lists: &[PathBuf],
    drawn: Vec<Wanted>,
    threads: usize,
    hand: Option<&InHand>,
    suspects: &HashMap<Name, usize>,
    look: &dyn Fn(Far) -> bool,
) -> Result<(String, bool), String> {
    let mut listed = Vec::new();
    for list in lists.iter().filter(|l| l.exists()) {
        match created::pipelines(list) {
            Ok(some) => listed.extend(some),
            Err(why) => tracing::warn!(why, "PC renderer: a list of pipelines is passed over"),
        }
    }
    // (A first start with nobody's list: the engine shows them while it runs, and [`super::met`] writes them down.)
    let has_list = !listed.is_empty();
    if !has_list {
        listed = alone(pack);
        tracing::info!("PC renderer: no list of the engine's pipelines is there yet: the {} of compute programs are compiled, which need none", listed.len());
    }
    let wanted = in_order(listed, drawn, SingleTarget::for_this_pc());
    let (failed, missing) = (Mutex::new(Vec::<String>::new()), Mutex::new(Vec::<(usize, Missing)>::new()));
    let (first, never) = (Mutex::new(HashMap::<usize, usize>::new()), AtomicUsize::new(0));
    // (What the PC had no memory for, one of them alone, waits for the next start.)
    let (aside, later) = (hand.map(InHand::aside).unwrap_or_default(), AtomicUsize::new(0));
    let mut looks = |n: usize| look(Far { looked: n as u32, ..Far::default() });
    let looked = each(wanted.len(), threads, &mut looks, &|i| match pipelines.missing(&wanted[i].1.0, wanted[i].1.1) {
        Ok((Missing::Nothing, _)) => {}
        Ok((Missing::Never, _)) => drop(never.fetch_add(1, Relaxed)),
        Ok((_, name)) if aside.contains(&name) => drop(later.fetch_add(1, Relaxed)),
        Ok((what, name)) => {
            lock(&missing).push((i, what));
            if let Some(&at) = suspects.get(&name) {
                lock(&first).insert(i, at);
            }
        }
        Err(why) => lock(&failed).push(why),
    });
    let mut missing = missing.into_inner().unwrap_or_else(PoisonError::into_inner);
    missing.sort_unstable_by_key(|(i, _)| *i);
    let never = never.into_inner();
    let there = wanted.len() - missing.len() - lock(&failed).len() - never - later.load(Relaxed);
    let mut turn = in_turn(&wanted, &missing, &|of| pipelines.work(of));
    let first = first.into_inner().unwrap_or_else(PoisonError::into_inner);
    turn.sort_by_key(|(i, _)| !first.contains_key(i));
    // (Behind this only what is made now counts, also for how far it is; the rest is as good as not looked at, and nobody hears that nothing is missing.)
    let left = turn.split_off(before_this_play(&turn, &wanted, &|i| first.contains_key(&i), plays_when_usual())).len();
    if left > 0 {
        tracing::info!("PC renderer: {} pipelines are made now, and {left} that runs do not usually draw with when the game is closed ({WHEN_USUAL})", turn.len());
    }
    if let Some(hand) = hand.filter(|_| looked) {
        // (Made after all, before the crash, or not wanted any more.)
        for (name, &at) in suspects.iter().filter(|(_, at)| !first.values().any(|a| a == *at)) {
            hand.ends(at);
            pipelines.broken().inspect(|b| b.is_well(*name));
        }
    }
    let work: u32 = turn.iter().map(|(_, work)| work).sum();
    let (done, took, began) = (AtomicU32::new(0), AtomicU32::new(0), Instant::now());
    let said = |made: usize| {
        let (done, took, minutes, failed) = (done.load(Relaxed), took.load(Relaxed), began.elapsed().as_secs_f64() / 60.0, lock(&failed));
        format!(
            "{made} of {} compiled in {minutes:.1} minutes, {:.0} % of the work ({done} ms expected, {took} on {threads} threads), {there} of {} were \
             there, {} cannot be{}; {}{}",
            turn.len(),
            f64::from(done) / f64::from(work.max(1)) * 100.0,
            wanted.len(),
            failed.len(),
            if never > 0 { format!(", {never} left out (this card goes without them, or the driver's compiler crashes on them)") } else { String::new() },
            pipelines.kept(),
            failed.first().map_or(String::new(), |f| format!("; the first that cannot be: {f}"))
        )
    };
    let (mut last, mut at) = (Instant::now(), 0);
    let stop_refused = stop_refused_on() && only_compiles().is_some();
    let refused_oom = AtomicU32::new(0);
    let mut looks = |made: usize| {
        at = made;
        if stop_refused && refuses_all(refused_oom.load(Relaxed), pipelines.has_new(), || filling::Memory::now().is_some_and(|now| now.is_there())) {
            tracing::warn!(
                "PC renderer: the driver has refused {} pipelines for want of memory and made none, and Windows has enough of it: this process ends ({STOP_REFUSED_SWITCH}=1). {REFUSED_MSG}: {}",
                refused_oom.load(Relaxed),
                said(made)
            );
            gone(REFUSES);
        }
        if last.elapsed() >= SAID {
            last = Instant::now();
            tracing::info!("PC renderer: compiling before play: {}", said(made));
        }
        let far = Far { looked: wanted.len() as u32, missing: turn.len() as u32, made: made as u32, work, done: done.load(Relaxed) };
        look(far) && pipelines.not_kept() < LOST
    };
    let make = |k: usize| {
        let (i, work) = turn[k];
        let (_, (of, quad)) = &wanted[i];
        let (began, suspect) = (Instant::now(), first.get(&i).copied());
        if let Some((hand, at)) = hand.zip(suspect)
            && !filling::waits_for_memory()
        {
            // (To try it now would only end this process, and say nothing of it.)
            hand.put_aside(at);
            later.fetch_add(1, Relaxed);
            done.fetch_add(work, Relaxed);
            return;
        }
        let mut place = suspect;
        let called = std::cell::Cell::new(None);
        let mut begins = |name, of: &dyn std::fmt::Display| {
            // (More than once where the driver refuses a form and another is behind it. A suspect has its place already, under the name of its first.)
            let is_another = called.replace(Some(name)).is_some_and(|before| before != name);
            if suspect.is_some() {
                filling::begins_alone();
            }
            if let Some(hand) = hand {
                if suspect.is_none() || is_another {
                    place = hand.goes_on(place, name, of);
                }
                if let Some(at) = place.filter(|_| suspect.is_some()) {
                    hand.alone(at);
                    hand.blames(!filling::has_it_no_chance());
                }
            }
        };
        let kept = pipelines.keep_told(of, *quad, &mut begins);
        // (Windows had nothing left to give: the next start has it made.)
        // (Of one that is made alone that counts too when there is some again by now.)
        let is_later = kept.as_ref().is_err_and(|why| filling::is_short() || suspect.is_some() && filling::is_fair() && for_want_of_memory(why));
        match kept {
            Err(why) if is_later => {
                if refused_for_memory(&why) {
                    refused_oom.fetch_add(1, Relaxed);
                }
                later.fetch_add(1, Relaxed);
            }
            Err(why) => {
                if refused_for_memory(&why) {
                    refused_oom.fetch_add(1, Relaxed);
                }
                lock(&failed).push(why);
            }
            Ok(_) => {}
        }
        took.fetch_add(began.elapsed().as_millis() as u32, Relaxed);
        if began.elapsed() >= COMPILED {
            FRESH.fetch_add(1, Relaxed);
        }
        if suspect.is_some() {
            // (The driver's own threads may be the ones that crash on it.)
            let since = Instant::now();
            driver::quiet(&mut |_| since.elapsed() < CALM);
        }
        if let Some((hand, at)) = hand.zip(place) {
            hand.ends(at);
        }
        if let Some((broken, name)) = pipelines.broken().zip(called.get()).filter(|_| suspect.is_some() && !is_later) {
            broken.is_well(name);
        }
        done.fetch_add(work, Relaxed);
    };
    let alone = turn.iter().filter(|(i, _)| first.contains_key(i)).count();
    let whole = looked
        && (alone == 0 || each(alone, 1, &mut looks, &make))
        && each(turn.len() - alone, threads, &mut |made| looks(alone + made), &|k| make(alone + k));
    if whole && !turn.is_empty() {
        // (What it gives Windows it betters behind everybody's back.)
        let since = Instant::now();
        driver::quiet(&mut |_| since.elapsed() < BETTERED && looks(turn.len()));
    }
    if pipelines.not_kept() >= LOST {
        tracing::warn!("PC renderer: what is compiled cannot be written: is the disk full?");
    }
    let later = later.load(Relaxed);
    if later > 0 {
        tracing::warn!("PC renderer: {later} pipelines were not made for want of memory; the next start makes them");
    }
    Ok((said(at), whole && has_list && later == 0 && left == 0))
}

/// Before play only what runs usually draw with ([`usual`]) and what this PC drew with is compiled, a third of the work; the rest behind the game
/// (`xiaohu-native native-later`), as after "Play now". Off: everything before play. (`docs/PC_RENDER.md`)
const WHEN_USUAL: &str = "XIAOHU_NATIVE_PLAY_WHEN_USUAL";

/// (Behind the game nobody waits, so all of it is made there. With AMD's compiler one process proves what another has made, and that goes by all of it.)
fn plays_when_usual() -> bool {
    xiaohu_native_core::switch::on(WHEN_USUAL) && !usual::all().is_empty() && !in_the_background() && !filling::amds_compiler()
}

/// How many of `turn` ([`in_turn`]) are made before this play: all, or with `usual_only` those that something was drawn with, here or in other runs (the
/// first number of [`in_order`]), and what an earlier process left to be tried alone, which goes first.
fn before_this_play(turn: &[(usize, u32)], wanted: &[(u8, Wanted)], goes_first: &dyn Fn(usize) -> bool, usual_only: bool) -> usize {
    if !usual_only {
        return turn.len();
    }
    turn.iter().take_while(|(i, _)| goes_first(*i) || wanted[*i].0 == 0).count()
}

/// This process has what others leave of the processor (`xiaohu-native native-later`). An honest pipeline may take any time then, and nobody waits for it.
fn in_the_background() -> bool {
    // SAFETY: a plain question about this process.
    unsafe { GetPriorityClass(GetCurrentProcess()) == IDLE_PRIORITY_CLASS.0 }
}

/// Since when the driver has been at each pipeline that is in hand, by its place and name and whether it is made alone.
#[derive(Default)]
struct AtWork(HashMap<(usize, Name, bool), Awake>);

/// One it has been at for too long.
#[derive(Debug, PartialEq)]
struct Endless {
    at: usize,
    name: Name,
    alone: bool,
}

impl AtWork {
    /// One look: whether it has been at one for longer than `among`, or than `alone` if that is made alone.
    fn looks(&mut self, hand: &InHand, among: Duration, alone: Duration) -> Option<Endless> {
        let now = hand.at_work();
        self.0.retain(|one, _| now.contains(one));
        now.into_iter().find_map(|one @ (at, name, is_alone)| {
            let since = *self.0.entry(one).or_insert_with(Awake::now);
            (since.elapsed() >= if is_alone { alone } else { among }).then_some(Endless { at, name, alone: is_alone })
        })
    }
}

/// Ends this process if the driver does not come back from a pipeline: the next one makes what is in hand now alone. What it does not come back from then
/// either is left out ([`leaves_out`]), so that whatever the driver does this step comes to an end.
fn ends_over_an_endless_one(broken: Option<&Broken>, sheet: &Sheet, at_work: &mut AtWork) {
    let tight = filling::is_tight();
    let times = if tight { 2 } else { 1 };
    let Some(one) = at_work.looks(&sheet.hand, ENDLESS * times, ENDLESS_ALONE * times) else { return };
    tracing::warn!(
        "PC renderer: the driver's compiler does not come back from {:032x} {}{}: this process ends, and another one goes on; {}",
        one.name,
        sheet.hand.called(one.at),
        if one.alone { ", which is made alone" } else { "" },
        filling::line()
    );
    if one.alone {
        leaves_out(broken, sheet, &one, tight);
    } else if let Some(broken) = broken {
        broken.flush();
    }
    gone(NO_END);
}

/// The driver did not come back from `one`, which was made alone. It is on the list from then on; if the PC had no memory left, only when that is so for the
/// second time, and until then this round goes on without it. (Said here and not by the next process: that one knows nothing of the time.)
fn leaves_out(broken: Option<&Broken>, sheet: &Sheet, one: &Endless, tight: bool) {
    let of = sheet.hand.called(one.at);
    let for_good = !tight || broken.is_some_and(|broken| broken.was_tried(one.name));
    if let Some(broken) = broken {
        if for_good { broken.never_ends(one.name, &of) } else { broken.endless_for_now(one.name, &of) };
    }
    if for_good && broken.is_some() {
        sheet.hand.ends(one.at);
    } else {
        sheet.hand.put_aside(one.at);
    }
    sheet.listed.fetch_add(1, Release);
}

/// The pipelines that are a program of the pack and nothing else: those of compute. (What draws has a state besides, which only the engine says.) The
/// engine creates one of each, and of what a first session has compiled they are most of the work (`docs/PC_RENDER.md`).
fn alone(pack: &Pack) -> Vec<Pipeline> {
    let of = |hash| Pipeline { compute: Some(hash), mesh: None, vertex: None, pixel: None, graphics: None };
    pack.programs().filter(|(_, stage)| *stage == Stage::Compute).map(|(hash, _)| of(hash)).collect()
}

/// The order to compile `missing` in (places in `wanted`: [`in_order`]), each with what it costs.
///
/// When the driver has just had the programs of a pipeline it is through with it in no time; but two threads with the same programs at the same time do
/// all of it twice. So of what is wanted alike, one with each pair of programs goes first, and of these the largest: the game would stand still for
/// longest because of them, and at the end the last of them would keep everybody waiting for one thread.
fn in_turn(wanted: &[(u8, Wanted)], missing: &[(usize, Missing)], work: &dyn Fn(&Pipeline) -> u32) -> Vec<(usize, u32)> {
    let mut known = HashSet::new();
    let costs = |&(i, what): &(usize, Missing)| {
        let (of, quad) = &wanted[i].1;
        let new = known.insert(([of.compute, of.mesh, of.vertex, of.pixel], *quad));
        let whole = if new { work(of).max(AGAIN) } else { AGAIN };
        (i, if what == Missing::Rest { whole.div_ceil(REST) } else { whole })
    };
    let mut turn: Vec<_> = missing.iter().map(costs).collect();
    turn.sort_by_key(|&(i, work)| (wanted[i].0, Reverse(work)));
    turn
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Does something for every number below `n`, on so many threads. Meanwhile `look` gets how many are done and says whether to go on; if not, what
/// is begun is brought to its end. Whether all were done.
fn each(n: usize, threads: usize, look: &mut dyn FnMut(usize) -> bool, does: &(dyn Fn(usize) + Sync)) -> bool {
    let (next, done, goes_on) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicBool::new(true));
    std::thread::scope(|s| {
        let work = |thread: usize| {
            while goes_on.load(Relaxed) {
                // (One always goes on.)
                if !filling::has_room(thread) && next.load(Relaxed) < n {
                    filling::stands_still(true);
                    std::thread::sleep(LOOK);
                    filling::stands_still(false);
                    continue;
                }
                let i = next.fetch_add(1, Relaxed);
                if i >= n {
                    break;
                }
                does(i);
                done.fetch_add(1, Relaxed);
            }
        };
        let all: Vec<_> = (0..threads.max(1)).map(|t| s.spawn(move || work(t))).collect();
        while all.iter().any(|t| !t.is_finished()) {
            if !look(done.load(Relaxed)) {
                goes_on.store(false, Relaxed);
            }
            std::thread::sleep(LOOK);
        }
    });
    look(done.load(Relaxed));
    done.load(Relaxed) == n
}

#[cfg(test)]
#[path = "prepare_tests.rs"]
mod tests;
