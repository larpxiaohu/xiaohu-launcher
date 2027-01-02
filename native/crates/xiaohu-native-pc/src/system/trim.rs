//! Memory the process does not touch goes back to Windows when the PC runs short of it (`docs/PC_SYSTEM.md`, "Memory goes back"). From Xiaohu Native's `ramtrim.rs`.
//!
//! Pages only leave the process's working set. What is in them stays: a page of a file is read again from there, one the process wrote comes
//! back from where Windows put it. What Windows has promised (the commit) does not get less.
//!
//! The driver holds a lock while it reads its files of programs, and pages that have to come back meanwhile have stopped a start in Xiaohu Native. So nothing is
//! done while a pipeline is wanted or the driver's own threads work, nor for a while after ([`Why::quiet`], [`FILES_QUIET`]).
use std::collections::{HashMap, HashSet};
use std::sync::Once;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::ProcessStatus::{K32EmptyWorkingSet, K32GetMappedFileNameW, K32GetProcessMemoryInfo, K32QueryWorkingSetEx, PROCESS_MEMORY_COUNTERS, PSAPI_WORKING_SET_EX_INFORMATION};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_GUARD, PAGE_NOCACHE, PAGE_READONLY, PAGE_WRITECOMBINE, VirtualQuery, VirtualUnlock,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;
const PAGE: usize = 4096;
/// The game's own memory lies below this ([`super::memory`]).
const OTHERS_FROM: usize = 1 << 40;

/// What goes back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Mode {
    Off = 0,
    /// What the graphics driver has mapped of its files with programs, when memory is short.
    Driver = 1,
    /// Those, and other files that are only read; also when the process has very much.
    Files = 2,
    /// Everything at once. (The next frames are long: the game wants much of it again.)
    Whole = 3,
}

impl Mode {
    /// By its name in Xiaohu Native's menu.
    pub(crate) fn named(name: &str) -> Option<Mode> {
        Some(match name {
            "driver-cache" => Mode::Driver,
            "soft" => Mode::Files,
            "whole" => Mode::Whole,
            "off" | "0" => Mode::Off,
            _ => return None,
        })
    }
}

static MODE: AtomicU8 = AtomicU8::new(0);
/// Bytes that went back since the start.
static WENT: AtomicU64 = AtomicU64::new(0);

/// Counts at once.
pub(crate) fn set(mode: Mode) {
    static THREAD: Once = Once::new();
    MODE.store(mode as u8, Relaxed);
    if mode != Mode::Off {
        THREAD.call_once(|| {
            if let Err(e) = std::thread::Builder::new().name("pc-trim".into()).spawn(work) {
                tracing::warn!("system: no memory goes back to Windows: {e}");
            }
        });
    }
}

fn mode() -> Mode {
    [Mode::Off, Mode::Driver, Mode::Files, Mode::Whole][usize::from(MODE.load(Relaxed)).min(3)]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Why {
    /// The PC has little memory left.
    Short,
    /// The process has very much of it.
    Large,
}

impl Why {
    /// So long nothing was compiled.
    fn quiet(self) -> Duration {
        Duration::from_secs(if self == Why::Short { 10 } else { 60 })
    }
}

/// The driver's own files are left alone for so long after something was compiled.
const FILES_QUIET: Duration = Duration::from_secs(60);

/// Whether something is to go back. `on`: it was so the last time, and goes on until there is some more room.
fn wanted(mode: Mode, total: u64, free: u64, has: u64, on: bool, careful: bool) -> Option<Why> {
    // (What the driver has mapped of its files, gigabytes after a first start, is worth more on a PC with 16 GB than waiting for the last three.)
    let least = if careful { 5 * GIB } else { 3 * GIB };
    let short = (total / 10).clamp(least, 8 * GIB) + if on { GIB } else { 0 };
    let large = (total / 5 * 2).clamp(6 * GIB, 20 * GIB);
    let large = if on { large - large / 8 } else { large };
    if mode == Mode::Off {
        None
    } else if free < short {
        Some(Why::Short)
    } else {
        (mode != Mode::Driver && has >= large).then_some(Why::Large)
    }
}

/// How long to wait after everything went back, which gave `gave` bytes.
fn rest(why: Why, gave: u64) -> Duration {
    Duration::from_secs(if why == Why::Short && gave >= 512 * MIB { 30 } else { 120 })
}

/// Of the driver's files with programs.
fn of_the_driver(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.ends_with(".nvph") || [r"\nvidia\dxcache\", r"\nvidia\glcache\", r"\amd\dxcache\", r"\amd\dxccache\", r"\d3dscache\"].iter().any(|folder| name.contains(folder))
}

/// Pages that are there, not held (`VirtualLock`) and not large ones, as (first, how many).
fn runs(flags: impl Iterator<Item = usize>) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (i, _) in flags.enumerate().filter(|(_, f)| f & (1 | 1 << 22 | 1 << 23) == 1) {
        match runs.last_mut() {
            Some((first, n)) if *first + *n == i => *n += 1,
            _ => runs.push((i, 1)),
        }
    }
    runs
}

/// What Windows says of `n` pages from `page` on (nothing: it does not say). It touches none of them.
fn flags(page: usize, n: usize) -> Vec<usize> {
    let ask = |i: usize| PSAPI_WORKING_SET_EX_INFORMATION { VirtualAddress: ((page + i) * PAGE) as *mut _, ..Default::default() };
    let mut said: Vec<_> = (0..n).map(ask).collect();
    // SAFETY: a question about this process, with room for the answers; it does not touch the pages.
    let known = unsafe { K32QueryWorkingSetEx(HANDLE(GetCurrentProcess()), said.as_mut_ptr().cast(), size_of_val(&said[..]) as u32) }.as_bool();
    // SAFETY: a number throughout.
    if known { said.iter().map(|page| unsafe { page.VirtualAttributes.Flags }).collect() } else { Vec::new() }
}

/// How many of these bytes are in the working set, in whole pages. It touches none of them.
pub(super) fn there(at: usize, bytes: usize) -> u64 {
    let mut pages = 0;
    let (mut page, end) = (at / PAGE, (at + bytes).div_ceil(PAGE));
    while page < end {
        let n = (end - page).min(1024);
        pages += flags(page, n).into_iter().filter(|flags| flags & 1 == 1).count();
        page += n;
    }
    (pages * PAGE) as u64
}

/// Takes the pages of these bytes out of the working set. How many bytes were there.
pub(super) fn take(at: usize, bytes: usize) -> u64 {
    let mut taken = 0;
    let (mut page, end) = (at / PAGE, (at + bytes).div_ceil(PAGE));
    while page < end {
        let n = (end - page).min(1024);
        for (first, n) in runs(flags(page, n).into_iter()) {
            // SAFETY: of pages that are not held this takes them out of the working set, and says that they were not held. If they are gone
            // by now it only fails.
            unsafe { VirtualUnlock(((page + first) * PAGE) as *const _, n * PAGE) };
            taken += (n * PAGE) as u64;
        }
        page += n;
    }
    taken
}

/// A stretch of a mapped file, and whether it is the driver's.
#[derive(Clone, Copy)]
struct Stretch {
    at: usize,
    bytes: usize,
    mapping: usize,
    driver: bool,
}

/// The mapped files outside the game's memory, those of the driver first.
fn files(all: bool) -> Vec<Stretch> {
    files_from(OTHERS_FROM, all)
}

/// Mapped files from address `from` on, those of the driver first.
fn files_from(from: usize, all: bool) -> Vec<Stretch> {
    const SMALLEST: usize = 1 << 20;
    let mut names: HashMap<usize, Option<bool>> = HashMap::new();
    let (mut list, mut at, mut asked) = (Vec::new(), from, 0u32);
    // SAFETY: noughts are fine for it.
    let mut said: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a question about this process, with room for the answer.
    while unsafe { VirtualQuery(at as *const _, &mut said, size_of::<MEMORY_BASIC_INFORMATION>()) } != 0 {
        let (base, bytes) = (said.BaseAddress as usize, said.RegionSize);
        if said.State == MEM_COMMIT && said.Type == MEM_MAPPED {
            // (Without a name it is not a file's, and somebody wrote it.)
            let driver = *names.entry(said.AllocationBase as usize).or_insert_with(|| {
                let mut name = [0u16; 520];
                // SAFETY: as above.
                let n = unsafe { K32GetMappedFileNameW(HANDLE(GetCurrentProcess()), base as *const _, &mut name) } as usize;
                (n > 0).then(|| of_the_driver(&String::from_utf16_lossy(&name[..n.min(name.len())])))
            });
            let only_read = said.Protect & (PAGE_GUARD | PAGE_NOCACHE | PAGE_WRITECOMBINE) == 0 && matches!(said.Protect & 0xff, PAGE_READONLY | PAGE_EXECUTE_READ);
            match driver {
                Some(true) => list.push(Stretch { at: base, bytes, mapping: said.AllocationBase as usize, driver: true }),
                Some(false) if all && only_read && bytes >= SMALLEST => list.push(Stretch { at: base, bytes, mapping: said.AllocationBase as usize, driver: false }),
                _ => {}
            }
        }
        let Some(next) = base.checked_add(bytes.max(PAGE)) else { break };
        if next <= at {
            break;
        }
        at = next;
        asked += 1;
        // (Each question takes a lock that others want as well.)
        if asked.is_multiple_of(64) {
            std::thread::yield_now();
        }
    }
    list.sort_by_key(|s| !s.driver);
    list
}

/// What mapped files lie in the process, for one log line a minute after the world is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct FilesSummary {
    driver_files: usize,
    driver_bytes: u64,
    driver_there: u64,
    other_files: usize,
    other_bytes: u64,
    other_there: u64,
    lowest: Option<usize>,
    below_floor: usize,
}

fn summarise_files(list: &[Stretch], mut in_ws: impl FnMut(usize, usize) -> u64) -> FilesSummary {
    let (mut driver_seen, mut other_seen) = (HashSet::new(), HashSet::new());
    let mut out = FilesSummary::default();
    for s in list {
        let ws = in_ws(s.at, s.bytes);
        out.lowest = Some(out.lowest.map_or(s.at, |low| low.min(s.at)));
        if s.at < OTHERS_FROM {
            out.below_floor += 1;
        }
        if s.driver {
            driver_seen.insert(s.mapping);
            out.driver_bytes += s.bytes as u64;
            out.driver_there += ws;
        } else {
            other_seen.insert(s.mapping);
            out.other_bytes += s.bytes as u64;
            out.other_there += ws;
        }
    }
    out.driver_files = driver_seen.len();
    out.other_files = other_seen.len();
    out
}

/// Working-set bytes of a stretch, asked 16 MiB at a time with a short rest so Windows' lock is not held.
fn there_gently(at: usize, bytes: usize) -> u64 {
    const STEP: usize = 16 << 20;
    let (mut in_ws, mut off) = (0, 0);
    while off < bytes {
        let chunk = STEP.min(bytes - off);
        in_ws += there(at + off, chunk);
        off += chunk;
        std::thread::sleep(Duration::from_millis(1));
    }
    in_ws
}

/// `XIAOHU_NATIVE_RAM_TRIM_TELLS=1` (off by default): that line. (It looks through all of the process' memory, the game's too, which nobody needs who plays.)
fn tells_files() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_RAM_TRIM_TELLS"))
}

/// One log line, once in a run: every mapped file of the driver and of the rest, from address 0 on, without changing what is trimmed.
fn tell_files() {
    let s = summarise_files(&files_from(0, true), there_gently);
    tracing::info!(
        "system: mapped files: {} of the driver ({} MiB, {} in the working set), {} others ({} MiB, {} in the working set); lowest at {:#x} ({} stretches below {:#x})",
        s.driver_files,
        s.driver_bytes / MIB,
        s.driver_there / MIB,
        s.other_files,
        s.other_bytes / MIB,
        s.other_there / MIB,
        s.lowest.unwrap_or(0),
        s.below_floor,
        OTHERS_FROM
    );
}

/// The PC's memory and what is free of it.
fn memory() -> Option<(u64, u64)> {
    super::ram::now().map(|ram| (ram.all, ram.free))
}

/// What the process has in memory.
fn has() -> u64 {
    let mut said = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: as above.
    let known = unsafe { K32GetProcessMemoryInfo(HANDLE(GetCurrentProcess()), &mut said, said.cb) }.as_bool();
    if known { said.WorkingSetSize as u64 } else { 0 }
}

/// The thread's work: looks once a second, and gives a little back at a time.
fn work() {
    const LOOKS: Duration = Duration::from_secs(1);
    const AT_A_TIME: usize = 4 << 20;
    const BETWEEN: Duration = Duration::from_millis(16);
    /// The list of files is made anew after so long.
    const LISTED: Duration = Duration::from_secs(60);
    let (mut busy, mut on) = (Instant::now(), false);
    let mut listed: Option<Instant> = None;
    let mut list = Vec::new();
    let mut whole: Option<(Instant, Duration)> = None;
    let mut told = (Instant::now(), 0);
    let (mut world_since, mut told_files) = (None, false);
    loop {
        std::thread::sleep(LOOKS);
        let mode = mode();
        if crate::render::compiles() {
            busy = Instant::now();
        }
        if !told_files && tells_files() && crate::render::frames::world_drawn() && world_since.get_or_insert_with(Instant::now).elapsed() >= LISTED && busy.elapsed() >= FILES_QUIET {
            told_files = true;
            tell_files();
        }
        let Some((total, free)) = memory() else { continue };
        let why = wanted(mode, total, free, has(), on, super::ram::is_careful());
        on = why.is_some();
        let Some(why) = why.filter(|why| busy.elapsed() >= why.quiet()) else { continue };
        if mode == Mode::Whole {
            if whole.is_none_or(|(since, rest)| since.elapsed() >= rest) {
                let (before, began) = (has(), Instant::now());
                // SAFETY: this process; what is in its memory stays as it is.
                let done = unsafe { K32EmptyWorkingSet(HANDLE(GetCurrentProcess())) }.as_bool();
                let gave = before.saturating_sub(has());
                WENT.fetch_add(gave, Relaxed);
                whole = Some((Instant::now(), rest(why, gave)));
                tracing::info!("system: memory went back ({why:?}, {} MiB were free): {} of {} MiB in {:?}{}", free / MIB, gave / MIB, before / MIB, began.elapsed(), if done { "" } else { "; Windows would not" });
            }
            continue;
        }
        if listed.is_none_or(|since| since.elapsed() >= LISTED) {
            (listed, list) = (Some(Instant::now()), files(mode == Mode::Files));
            list.reverse();
        }
        let began = Instant::now();
        while began.elapsed() < LOOKS && !crate::render::compiles() {
            let Some(next) = list.last_mut() else { break };
            if next.driver && busy.elapsed() < FILES_QUIET {
                break;
            }
            let bytes = next.bytes.min(AT_A_TIME);
            let taken = take(next.at, bytes);
            (next.at, next.bytes) = (next.at + bytes, next.bytes - bytes);
            if next.bytes == 0 {
                list.pop();
            }
            WENT.fetch_add(taken, Relaxed);
            if taken > 0 {
                std::thread::sleep(BETWEEN);
            }
        }
        let went = WENT.load(Relaxed);
        if went > told.1 && told.0.elapsed() >= Duration::from_secs(30) {
            tracing::info!("system: memory went back ({why:?}, {} MiB were free): {} MiB of files, {} since the start", free / MIB, (went - told.1) / MIB, went / MIB);
            told = (Instant::now(), went);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_begins_at_a_line_and_goes_on_a_little() {
        let total = 32 * GIB;
        let wanted = |mode, total, free, has, on| super::wanted(mode, total, free, has, on, false);
        assert_eq!(super::wanted(Mode::Driver, 16 * GIB, 4 * GIB, GIB, false, true), Some(Why::Short));
        assert_eq!(wanted(Mode::Driver, 16 * GIB, 4 * GIB, GIB, false), None);
        assert_eq!(wanted(Mode::Files, total, 3 * GIB, GIB, false), Some(Why::Short));
        assert_eq!(wanted(Mode::Files, total, 4 * GIB, GIB, false), None);
        assert_eq!(wanted(Mode::Files, total, 4 * GIB, GIB, true), Some(Why::Short));
        assert_eq!(wanted(Mode::Files, total, 9 * GIB, 13 * GIB, false), Some(Why::Large));
        assert_eq!((wanted(Mode::Driver, total, 9 * GIB, 13 * GIB, false), wanted(Mode::Off, total, 0, 30 * GIB, true)), (None, None));
    }

    #[test]
    fn only_pages_that_are_there_and_nobody_holds_go() {
        assert_eq!(runs([1, 1, 0, 1 | 1 << 22, 1, 1 | 1 << 23, 1, 1].into_iter()), [(0, 2), (4, 1), (6, 2)]);
        assert!(of_the_driver(r"\Device\HarddiskVolume3\Users\a\AppData\Local\NVIDIA\DXCache\12ab.nvph") && !of_the_driver(r"\Device\HarddiskVolume3\a\render.pack"));
        assert_eq!(["driver-cache", "soft", "whole", "off", "what"].map(Mode::named), [Some(Mode::Driver), Some(Mode::Files), Some(Mode::Whole), Some(Mode::Off), None]);
    }

    #[test]
    fn what_goes_back_is_the_same_when_it_is_read_again() {
        let bytes: Vec<u8> = (0..1usize << 20).map(|i| (i * 7 + i / 4096) as u8).collect();
        let copy = bytes.clone();
        assert!(there(bytes.as_ptr() as usize, bytes.len()) >= bytes.len() as u64 / 2);
        assert!(take(bytes.as_ptr() as usize, bytes.len()) >= bytes.len() as u64 / 2);
        // (Asking where they are does not bring them back; reading them does.)
        assert!(there(bytes.as_ptr() as usize, bytes.len()) <= bytes.len() as u64 / 2);
        assert_eq!(bytes, copy);
        assert!(there(bytes.as_ptr() as usize, bytes.len()) >= bytes.len() as u64 / 2);
    }

    #[test]
    fn files_summary_counts_driver_and_other_mappings_and_lowest_address() {
        let list = [
            Stretch { at: 0x2000_0000, bytes: 10 << 20, mapping: 0x2000_0000, driver: true },
            Stretch { at: 0x2100_0000, bytes: 6 << 20, mapping: 0x2000_0000, driver: true },
            Stretch { at: OTHERS_FROM + 0x1000, bytes: 40 << 20, mapping: OTHERS_FROM + 0x1000, driver: false },
            Stretch { at: OTHERS_FROM + 0x500_0000, bytes: 20 << 20, mapping: OTHERS_FROM + 0x500_0000, driver: false },
        ];
        let s = summarise_files(&list, |_, bytes| (bytes / 2) as u64);
        assert_eq!(
            s,
            FilesSummary {
                driver_files: 1,
                driver_bytes: 16 * MIB,
                driver_there: 8 * MIB,
                other_files: 2,
                other_bytes: 60 * MIB,
                other_there: 30 * MIB,
                lowest: Some(0x2000_0000),
                below_floor: 2,
            }
        );
        assert_eq!(summarise_files(&[], |_, _| 0), FilesSummary::default());
    }
}
