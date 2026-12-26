//! Reads the driver's compiled programs into Windows' file cache before the pipelines ask for
//! them (`XIAOHU_DRIVER_CACHE_AHEAD=1`, default off).
//!
//! The driver keeps the second half of each pipeline with Windows, in one database for each
//! program path (`%LOCALAPPDATA%\D3DSCache\<number>\*.dxcache`, 0.6 to 1.8 GB). A start makes some
//! 9,300 pipelines and every one looks there, page by page and under one lock. Out of the file
//! cache a look-up takes 0.05 ms, from the drive 0.8 ms (measured 26 Dec 2026 on a SATA drive, 600
//! look-ups each; 2 to 4 ms in a program with low drive priority, see `start_priority`). With the
//! file not in memory (the first start after the PC was started, or after memory was short) that
//! may be 15 s of a start (reckoned, not measured in the game). One plain read of the file from
//! front to back takes a few seconds.
//!
//! It only reads, shares the file with whoever writes it, and what it read lies in Windows' own
//! cache: nobody's memory, given up at once when somebody needs it. A stretch that somebody has
//! locked is stepped over. Where the title lies on the same drive its own reads go first. The
//! read ends with the start's pipelines: after them nobody asks for the rest.

use std::io::{Read as _, Seek as _, SeekFrom};
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::AsRawHandle as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// A smaller database is a helper's or a new one: nothing to win.
const LEAST: u64 = 64 << 20;
/// Far more than any seen (1.9 GB): such a one would hold the drive for the whole start.
const MOST: u64 = 4 << 30;
/// The database names its program in its first pages.
const HEAD: u64 = 64 << 10;
/// Free memory that must be left beside the file at the start.
const LEAVE_FREE: u64 = 4 << 30;
/// Below this much free memory the read ends: Windows would drop what was read first.
const STOP_FREE: u64 = 2 << 30;
const PIECE: usize = 1 << 20;
/// After this much read it is asked again whether to stop.
const ASK_EVERY: u64 = 16 << 20;
/// For all files together: by then the pipelines have looked themselves.
const LONGEST: Duration = Duration::from_secs(30);
/// `ERROR_LOCK_VIOLATION`: somebody holds a lock on a part of what was asked for. SQLite keeps
/// its locks 1 GB into the file, so a larger one can meet them in the middle.
const LOCKED: i32 = 33;

/// Begins the read on a thread of its own. To be called once, as early in a start as the log is
/// there. `title` is the title's program: the drive it is on tells whether the two reads meet.
pub fn begin(title: &Path) {
    if !xiaohu_core::switch::on_either("XIAOHU_DRIVER_CACHE_AHEAD", "VICTORY_DRIVER_CACHE_AHEAD") {
        return;
    }
    let Some(root) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) else {
        return;
    };
    let root = PathBuf::from(root).join("D3DSCache");
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let title = title.to_path_buf();
    // Without the thread the start is as before. Nobody waits for it: it ends with the process.
    let _ = std::thread::Builder::new()
        .name("xiaohu-driver-cache".into())
        .spawn(move || read(&root, &exe, &title));
}

fn read(root: &Path, exe: &Path, title: &Path) {
    let began_all = Instant::now();
    let warmed = Ended::default();
    let gives_way = same_drive(root, title);
    let files = databases(root, &exe.to_string_lossy());
    if files.is_empty() {
        tracing::info!("driver cache: Windows keeps none for this program yet: nothing read ahead");
        return;
    }
    for (path, bytes) in files {
        let free = free_memory();
        if let Some(why) = against(bytes, free) {
            tracing::info!(mb = bytes >> 20, free_mb = free >> 20, "driver cache: not read ahead, {why}");
            continue;
        }
        let began = Instant::now();
        let done = through(&path, gives_way, || {
            warmed.now(xiaohu_gpu::pipeline::warming_up())
                || free_memory() < STOP_FREE
                || began_all.elapsed() > LONGEST
        });
        let ms = began.elapsed().as_millis() as u64;
        match done {
            Ok((read, whole)) => tracing::info!(
                mb = read >> 20,
                of_mb = bytes >> 20,
                ms,
                mb_a_second = (read >> 20) * 1000 / ms.max(1),
                whole,
                gives_way,
                "driver cache: read ahead into Windows' file cache (XIAOHU_DRIVER_CACHE_AHEAD)"
            ),
            Err(error) => tracing::info!(%error, ms, "driver cache: could not be read ahead"),
        }
    }
}

/// What speaks against reading a file of `bytes` with `free` bytes of memory free.
fn against(bytes: u64, free: u64) -> Option<&'static str> {
    if bytes > MOST {
        Some("the file is too large")
    } else if free < bytes + LEAVE_FREE {
        Some("too little memory is free")
    } else {
        None
    }
}

/// Whether the start's pipelines, seen at work before, are all made.
#[derive(Default)]
struct Ended(std::cell::Cell<bool>);

impl Ended {
    fn now(&self, at_work: bool) -> bool {
        if at_work {
            self.0.set(true);
        }
        self.0.get() && !at_work
    }
}

/// Whether both lie on one drive (by its letter, links followed). Not known counts as yes: the
/// title's reads must not wait.
fn same_drive(a: &Path, b: &Path) -> bool {
    use std::path::{Component, Prefix};
    let letter = |p: &Path| {
        let p = std::fs::canonicalize(p).ok()?;
        match p.components().next()? {
            Component::Prefix(prefix) => match prefix.kind() {
                Prefix::Disk(l) | Prefix::VerbatimDisk(l) => Some(l.to_ascii_uppercase()),
                _ => None,
            },
            _ => None,
        }
    };
    match (letter(a), letter(b)) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

/// The databases under `root` that name `exe` as their program, with their sizes.
fn databases(root: &Path, exe: &str) -> Vec<(PathBuf, u64)> {
    let exe = exe.strip_prefix(r"\\?\").unwrap_or(exe).to_lowercase();
    let mut found = Vec::new();
    for dir in std::fs::read_dir(root).into_iter().flatten().flatten() {
        for file in std::fs::read_dir(dir.path()).into_iter().flatten().flatten() {
            let path = file.path();
            if path.extension().is_none_or(|e| !e.eq_ignore_ascii_case("dxcache")) {
                continue;
            }
            // Of the file, not of its entry in the folder: that one lags behind while it grows.
            let Some(bytes) = std::fs::metadata(&path).ok().map(|m| m.len()).filter(|b| *b >= LEAST) else {
                continue;
            };
            let mut head = Vec::new();
            let read = open(&path).and_then(|f| f.take(HEAD).read_to_end(&mut head));
            if read.is_ok() && names(&head, &exe) {
                found.push((path, bytes));
            }
        }
    }
    found
}

/// Whether `head` holds the path `exe` (in lower case).
fn names(head: &[u8], exe: &str) -> bool {
    !exe.is_empty() && String::from_utf8_lossy(head).to_lowercase().contains(exe)
}

/// Reads the file from front to back and drops it; with `gives_way` its reads go after others'.
/// The bytes read, and whether that was all.
fn through(path: &Path, gives_way: bool, stop: impl Fn() -> bool) -> std::io::Result<(u64, bool)> {
    let mut file = open(path)?;
    if gives_way {
        // Refused, the reads are usual ones.
        let _ = after_others(&file);
    }
    let mut piece = vec![0_u8; PIECE];
    let (mut at, mut read, mut asked_at) = (0_u64, 0_u64, 0_u64);
    let mut whole = true;
    loop {
        if at >= asked_at {
            if stop() {
                return Ok((read, false));
            }
            asked_at = at + ASK_EVERY;
        }
        match file.read(&mut piece) {
            Ok(0) => return Ok((read, whole)),
            Ok(n) => {
                at += n as u64;
                read += n as u64;
            }
            Err(error) if error.raw_os_error() == Some(LOCKED) => {
                whole = false;
                at = file.seek(SeekFrom::Start(at + PIECE as u64))?;
            }
            Err(error) => return Err(error),
        }
    }
}

/// Gives this handle's reads the low drive priority. Whether Windows took it.
fn after_others(file: &std::fs::File) -> bool {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_IO_PRIORITY_HINT_INFO, FileIoPriorityHintInfo, IoPriorityHintLow, SetFileInformationByHandle,
    };
    /// Windows refuses the structure at an address that is no multiple of 8.
    #[repr(C, align(8))]
    struct Hint(FILE_IO_PRIORITY_HINT_INFO);
    let hint = Hint(FILE_IO_PRIORITY_HINT_INFO { PriorityHint: IoPriorityHintLow });
    // SAFETY: the handle is open for the call, and pointer and size name the one structure.
    unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileIoPriorityHintInfo,
            (&raw const hint.0).cast(),
            size_of::<FILE_IO_PRIORITY_HINT_INFO>() as u32,
        ) != 0
    }
}

/// Opened so that nobody else is kept from writing, renaming or deleting it.
fn open(path: &Path) -> std::io::Result<std::fs::File> {
    const READ_WRITE_DELETE: u32 = 7;
    std::fs::OpenOptions::new().read(true).share_mode(READ_WRITE_DELETE).open(path)
}

fn free_memory() -> u64 {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: `m` is a structure of the size it names.
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 { 0 } else { m.ullAvailPhys }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("xiaohu-driver-cache-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("0123")).unwrap();
        dir
    }

    #[test]
    fn a_program_is_found_by_its_path_whatever_the_letters_case() {
        let head = b"SQLite format 3\0....E:\\Games\\X\\target\\release\\victory.exe\0";
        assert!(names(head, r"e:\games\x\target\release\victory.exe"));
        assert!(!names(head, r"e:\games\y\target\release\victory.exe"));
        assert!(!names(head, ""));
    }

    #[test]
    fn only_a_large_database_of_this_program_is_taken() {
        let dir = place("found");
        let file = dir.join("0123").join("a.dxcache");
        std::fs::write(&file, b"..C:\\A\\victory.exe..").unwrap();
        assert!(databases(&dir, r"C:\A\victory.exe").is_empty(), "small");
        std::fs::OpenOptions::new().write(true).open(&file).unwrap().set_len(LEAST).unwrap();
        assert_eq!(databases(&dir, r"\\?\C:\A\victory.exe"), [(file, LEAST)]);
        assert!(databases(&dir, r"C:\B\victory.exe").is_empty(), "another program's");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_whole_file_is_read_and_a_stop_ends_it() {
        let dir = place("read");
        let file = dir.join("0123").join("b.dxcache");
        std::fs::write(&file, vec![7_u8; 3 * PIECE + 5]).unwrap();
        assert_eq!(through(&file, false, || false).unwrap(), (3 * PIECE as u64 + 5, true));
        assert_eq!(through(&file, true, || true).unwrap(), (0, false));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_giant_file_or_short_memory_speaks_against_it() {
        assert_eq!(against(2 << 30, 10 << 30), None, "a PC with 16 GB after its start");
        assert!(against(2 << 30, 5 << 30).is_some());
        assert!(against(2 << 30, 0).is_some(), "Windows did not say");
        assert!(against(10 << 30, 60 << 30).is_some());
    }

    #[test]
    fn a_locked_stretch_is_stepped_over() {
        use windows_sys::Win32::Storage::FileSystem::LockFile;
        let dir = place("locked");
        let file = dir.join("0123").join("c.dxcache");
        std::fs::write(&file, vec![7_u8; 3 * PIECE]).unwrap();
        let holder = std::fs::OpenOptions::new().read(true).write(true).open(&file).unwrap();
        // SAFETY: the handle is open for the call.
        assert_ne!(unsafe { LockFile(holder.as_raw_handle(), PIECE as u32 + 9, 0, 1, 0) }, 0);
        assert_eq!(through(&file, false, || false).unwrap(), (2 * PIECE as u64, false));
        drop(holder);
        assert_eq!(through(&file, false, || false).unwrap(), (3 * PIECE as u64, true));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_missing_file_is_an_error_and_an_open_one_can_be_written_and_deleted() {
        let dir = place("shared");
        let file = dir.join("0123").join("d.dxcache");
        assert!(through(&file, false, || false).is_err());
        assert!(databases(&dir.join("nowhere"), r"C:\A\victory.exe").is_empty());
        std::fs::write(&file, b"1234").unwrap();
        let mut ours = open(&file).unwrap();
        assert!(after_others(&ours), "Windows takes the low drive priority");
        std::fs::write(&file, b"56789").unwrap();
        let mut text = Vec::new();
        ours.read_to_end(&mut text).unwrap();
        assert_eq!(text, b"56789");
        assert!(std::io::Write::write(&mut ours, b"x").is_err(), "it can only read");
        std::fs::remove_file(&file).unwrap();
        drop(ours);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_end_of_the_pipelines_counts_only_after_their_beginning() {
        let ended = Ended::default();
        assert!(!ended.now(false), "not begun");
        assert!(!ended.now(true));
        assert!(ended.now(false));
    }

    #[test]
    fn an_unknown_drive_counts_as_the_same() {
        let here = std::env::temp_dir();
        assert!(same_drive(&here, &here));
        assert!(same_drive(&here, &here.join("xiaohu-there-is-no-such-file")));
    }
}
