//! One running game for a title and a data folder. Two of them write the same
//! save: both take the next version's number, remove each other's half-written
//! folder and tidy away what the other has just committed.
//!
//! A start holds a lock on a file in the data folder until its process ends. The
//! lock is Windows' own: it goes with the process, however that ends, and none is
//! there after a power cut; the file that stays behind means nothing. Another data
//! folder has another file, so games on different ones run beside each other.
//!
//! `.saves-in-use` (`settings::save_share`) is another matter: there any number of
//! games keep an import out.

use std::fs::{File, OpenOptions};
use std::io::{self, Read as _, Seek as _, Write as _};
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::AsRawHandle as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{ERROR_LOCK_VIOLATION, HWND, LPARAM};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_SHARE_READ, FILE_SHARE_WRITE, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY,
    LockFileEx,
};
use windows_sys::Win32::System::IO::{OVERLAPPED, OVERLAPPED_0, OVERLAPPED_0_0};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
};

/// `0` starts a second game on the same saves, as before.
const SWITCH: &str = "XIAOHU_ONE_GAME";
const SWITCH_ALIAS: &str = "VICTORY_ONE_GAME";

/// The byte that is locked: far behind the few the file has, so that those can be
/// read meanwhile (a lock keeps others from reading what it covers).
const LOCKED_BYTE: u32 = 1 << 30;

/// How long a start waits for the game that holds the saves.
#[derive(Debug, Clone, Copy)]
pub struct Waits {
    /// While it has a window. A game that is closing keeps its window for 15 s at
    /// most (`modules::lifecycle`); after that somebody plays.
    pub open: Duration,
    /// While it has none. It is closing, and Windows takes back its memory, 20 GB
    /// and more, part of it from the page file; or it is only just starting.
    pub closing: Duration,
}

impl Waits {
    pub const AT_START: Self = Self {
        open: Duration::from_secs(20),
        closing: Duration::from_secs(60),
    };
}

/// The title is this process's on that data folder as long as this lives.
#[derive(Debug)]
pub struct OnlyGame(#[allow(dead_code)] File);

/// For a start of the title, before it touches the saves; held while it runs.
///
/// Waits for a game that is just closing, and says so once through `say`. The
/// error is a text for the player: another game holds these saves. `Ok(None)` where
/// that cannot be known (a drive without locks, a folder that cannot be written):
/// that is no reason not to play.
pub fn hold(
    data_dir: &Path,
    title_id: u32,
    waits: Waits,
    say: impl FnMut(&str),
) -> Result<Option<OnlyGame>, String> {
    if !xiaohu_core::switch::asked_either(SWITCH, SWITCH_ALIAS).unwrap_or(true) {
        tracing::warn!("saves: {SWITCH}=0, a second game on the same saves is not noticed");
        return Ok(None);
    }
    hold_with(data_dir, title_id, waits, say, lock, shows_a_window)
}

fn hold_with(
    data_dir: &Path,
    title_id: u32,
    waits: Waits,
    mut say: impl FnMut(&str),
    lock: impl Fn(&File) -> io::Result<bool>,
    shows_a_window: impl Fn(u32) -> bool,
) -> Result<Option<OnlyGame>, String> {
    let unknown = |e: io::Error| {
        tracing::warn!(error = %e, "saves: a second game on the same saves would not be noticed");
        Ok(None)
    };
    let mut file = match open(&file_in(data_dir, title_id)) {
        Ok(file) => file,
        Err(e) => return unknown(e),
    };
    let began = Instant::now();
    let mut said = false;
    loop {
        match lock(&file) {
            Ok(true) => break,
            Ok(false) => {}
            Err(e) => return unknown(e),
        }
        let open = holder(&mut file).is_some_and(&shows_a_window);
        let limit = if open { waits.open } else { waits.closing };
        let waited = began.elapsed();
        if waited >= limit {
            tracing::error!(
                open,
                waited_s = waited.as_secs(),
                "saves: another game holds them"
            );
            return Err(if open {
                xiaohu_core::i18n::text("saves.game_runs").to_owned()
            } else {
                xiaohu_core::i18n::format("saves.game_ends", &[&waited.as_secs()])
            });
        }
        // The game a restart has just ended is mostly gone at the first look.
        if !said && waited >= Duration::from_millis(500) {
            said = true;
            let what = if open {
                "another Xiaohu is open with these saves"
            } else {
                "the Xiaohu of before has not ended yet, Windows still takes back its memory"
            };
            say(&format!(
                "{what}; waiting up to {} s for its end",
                limit.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if said {
        tracing::info!(
            waited_s = began.elapsed().as_secs(),
            "saves: the game of before has ended"
        );
    }
    if let Err(e) = sign(&mut file) {
        tracing::debug!(error = %e, "saves: the holder's process number is not written");
    }
    Ok(Some(OnlyGame(file)))
}

fn file_in(data_dir: &Path, title_id: u32) -> PathBuf {
    data_dir.join(format!(".game-{title_id:08X}-in-use"))
}

/// Shared for reading and writing, not for deleting: with the file gone the next
/// start would lock a new one beside the running game.
fn open(path: &Path) -> io::Result<File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let with = |write: bool| {
        let mut options = OpenOptions::new();
        options
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
        if write {
            options.write(true).create(true).truncate(false);
        }
        options.open(path)
    };
    let mut waits = xiaohu_core::host_files::START_WAITS_MS.iter();
    loop {
        match with(true) {
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32 | 33)) => {
                // Opened for reading it can be locked all the same, but not signed: a start
                // that finds it held would take the number in it for the holder's. So only
                // where waiting is of no use.
                let marked = std::fs::metadata(path).is_ok_and(|m| m.permissions().readonly());
                match waits.next() {
                    Some(&ms) if !marked => std::thread::sleep(Duration::from_millis(ms)),
                    _ => return with(false).map_err(|_| e),
                }
            }
            opened => return opened,
        }
    }
}

/// Whether the lock is ours now; `false` while another process has it, an error
/// where the drive knows no locks.
fn lock(file: &File) -> io::Result<bool> {
    let mut at = OVERLAPPED {
        Internal: 0,
        InternalHigh: 0,
        Anonymous: OVERLAPPED_0 {
            Anonymous: OVERLAPPED_0_0 {
                Offset: LOCKED_BYTE,
                OffsetHigh: 0,
            },
        },
        hEvent: std::ptr::null_mut(),
    };
    // SAFETY: a live synchronous file and a live OVERLAPPED that names the place.
    let ok = unsafe {
        LockFileEx(
            file.as_raw_handle(),
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &mut at,
        )
    };
    if ok != 0 {
        return Ok(true);
    }
    match io::Error::last_os_error() {
        e if e.raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32) => Ok(false),
        e => Err(e),
    }
}

/// Puts this process's number into the file, for a start that finds it held.
fn sign(file: &mut File) -> io::Result<()> {
    file.set_len(0)?;
    file.rewind()?;
    writeln!(file, "{}", std::process::id())
}

/// The number of the process that holds the file. For a moment after it took the
/// lock it can still be that of the one before.
fn holder(file: &mut File) -> Option<u32> {
    let mut text = String::new();
    file.rewind().ok()?;
    file.take(16).read_to_string(&mut text).ok()?;
    text.trim().parse().ok()
}

/// Whether a process has a window the player can see.
fn shows_a_window(process: u32) -> bool {
    struct Search {
        process: u32,
        found: bool,
    }
    unsafe extern "system" fn look(window: HWND, search: LPARAM) -> i32 {
        // SAFETY: `search` is the `Search` below, live for the whole enumeration,
        // which runs on this thread alone.
        let search = unsafe { &mut *(search as *mut Search) };
        let mut process = 0;
        // SAFETY: a window handle Windows has just given and a valid output.
        let visible = unsafe {
            GetWindowThreadProcessId(window, &mut process);
            IsWindowVisible(window) != 0
        };
        search.found = visible && process == search.process;
        i32::from(!search.found)
    }
    let mut search = Search {
        process,
        found: false,
    };
    // SAFETY: the callback gets the address of `search`, which outlives the call.
    unsafe { EnumWindows(Some(look), &raw mut search as LPARAM) };
    search.found
}

#[cfg(test)]
mod tests {
    use super::*;

    const TITLE: u32 = 0x7952_987A;
    const NONE: Waits = Waits {
        open: Duration::ZERO,
        closing: Duration::ZERO,
    };

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("xiaohu-one-game-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            Self(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn start(data_dir: &Path, waits: Waits) -> Result<Option<OnlyGame>, String> {
        hold(data_dir, TITLE, waits, |_| {})
    }

    #[test]
    fn a_second_game_on_the_same_saves_is_refused_and_one_on_others_is_not() {
        let dir = Dir::new("second");
        let data = dir.0.join("data");
        let first = start(&data, NONE).unwrap();
        assert!(first.is_some());
        let why = start(&data, NONE).unwrap_err();
        assert!(!why.is_empty() && !why.contains("saves.game"), "{why}");
        // Another data folder, and another title in this one.
        assert!(start(&dir.0.join("other"), NONE).unwrap().is_some());
        assert!(hold(&data, 0, NONE, |_| {}).unwrap().is_some());
        // The file cannot be taken away from under the running game.
        assert!(std::fs::remove_file(file_in(&data, TITLE)).is_err());
        drop(first);
        assert!(start(&data, NONE).unwrap().is_some());
    }

    #[test]
    fn a_start_waits_for_a_game_that_is_closing_and_says_so_once() {
        let dir = Dir::new("closing");
        let closing = start(&dir.0, NONE).unwrap().unwrap();
        let ends = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(900));
            drop(closing);
        });
        let mut said = Vec::new();
        let next = hold_with(
            &dir.0,
            TITLE,
            Waits::AT_START,
            |text| said.push(text.to_owned()),
            lock,
            |_| false,
        );
        ends.join().unwrap();
        assert!(next.unwrap().is_some());
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(
            said[0].contains("has not ended yet") && said[0].contains("60 s"),
            "{said:?}"
        );
    }

    #[test]
    fn a_game_with_a_window_is_not_waited_for_as_long() {
        let dir = Dir::new("window");
        let _playing = start(&dir.0, NONE).unwrap().unwrap();
        let waits = Waits {
            open: Duration::ZERO,
            closing: Duration::from_secs(60),
        };
        let own = std::process::id();
        let began = Instant::now();
        let open = hold_with(&dir.0, TITLE, waits, |_| {}, lock, |process| process == own);
        assert!(
            began.elapsed() < Duration::from_secs(30),
            "the holder's number is read beside its lock"
        );
        let closing = hold_with(&dir.0, TITLE, NONE, |_| {}, lock, |_| false);
        assert_ne!(open.unwrap_err(), closing.unwrap_err());
    }

    #[test]
    fn a_drive_without_locks_and_a_folder_that_cannot_be_made_refuse_nobody() {
        let dir = Dir::new("no-locks");
        // ERROR_INVALID_FUNCTION and ERROR_NOT_SUPPORTED, as such drives answer.
        for code in [1, 50] {
            let no_locks = |_: &File| Err(io::Error::from_raw_os_error(code));
            let started = hold_with(&dir.0, TITLE, NONE, |_| {}, no_locks, |_| true);
            assert!(started.unwrap().is_none());
        }
        let file = dir.0.join("a-file");
        std::fs::write(&file, "x").unwrap();
        assert!(start(&file.join("data"), NONE).unwrap().is_none());
    }

    #[test]
    fn a_file_left_behind_and_a_read_only_one_are_no_running_game() {
        let dir = Dir::new("left");
        std::fs::create_dir_all(&dir.0).unwrap();
        let path = file_in(&dir.0, TITLE);
        std::fs::write(&path, format!("{}\n", std::process::id())).unwrap();
        assert!(start(&dir.0, NONE).unwrap().is_some());
        let mut permissions = std::fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&path, permissions).unwrap();
        let first = start(&dir.0, NONE).unwrap();
        assert!(first.is_some());
        assert!(start(&dir.0, NONE).is_err());
    }

    /// A scanner that lets others only read must not leave the number of the game of
    /// before in the file: the next start would look for that one's window.
    #[test]
    fn a_file_held_for_a_moment_is_still_signed() {
        let dir = Dir::new("signed");
        std::fs::create_dir_all(&dir.0).unwrap();
        let path = file_in(&dir.0, TITLE);
        std::fs::write(&path, "1\n").unwrap();
        let scanner = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&path)
            .unwrap();
        let ends = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(scanner);
        });
        let playing = start(&dir.0, NONE).unwrap();
        ends.join().unwrap();
        assert!(playing.is_some());
        let signed = std::fs::read_to_string(&path).unwrap();
        assert_eq!(signed.trim(), std::process::id().to_string());
        assert!(start(&dir.0, NONE).is_err());
    }

    /// Run by the test below in a process of its own; does nothing otherwise.
    #[test]
    fn a_game_that_never_ends() {
        let Ok(data) = std::env::var("ONE_GAME_TEST_CHILD") else {
            return;
        };
        let _playing = start(Path::new(&data), NONE).unwrap().unwrap();
        println!("PLAYING");
        let _ = io::stdout().flush();
        std::thread::sleep(Duration::from_secs(120));
    }

    #[test]
    fn a_killed_game_leaves_no_lock_behind() {
        use std::io::BufRead as _;
        let dir = Dir::new("killed");
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "one_game::tests::a_game_that_never_ends",
                "--nocapture",
            ])
            .args(["--test-threads=1"])
            .env("ONE_GAME_TEST_CHILD", &dir.0)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let out = io::BufReader::new(child.stdout.take().unwrap());
        let playing = out.lines().any(|line| line.unwrap().contains("PLAYING"));
        let beside = start(&dir.0, NONE);
        child.kill().unwrap();
        let next = start(&dir.0, Waits::AT_START);
        child.wait().unwrap();
        assert!(playing);
        assert!(beside.is_err());
        assert!(next.unwrap().is_some());
    }

    #[test]
    fn a_process_without_a_window_shows_none() {
        assert!(!shows_a_window(0));
    }
}
