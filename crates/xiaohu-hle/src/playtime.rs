//! Elapsed time with the title running, checkpointed beside its settings.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, TryLockError};
use std::time::{Duration, Instant};

static SESSION: OnceLock<Session> = OnceLock::new();

/// The waiting thread looks at the clock this often.
const BEAT_SECS: u64 = 60;
/// After a longer silence than this the PC was asleep: the clock runs on
/// while no thread does.
const ASLEEP_SECS: u64 = 90;

struct Session {
    path: PathBuf,
    started: Instant,
    // Time from other sessions, so that the menu never waits on a disk write.
    previous: AtomicU64,
    known: AtomicBool,
    saved: Mutex<u64>,
    // The last beat (high half) and the time asleep before it, in seconds
    // since `started`: one word, so that no reader sees half of a change.
    clock: AtomicU64,
}

fn read_total(path: &Path) -> io::Result<u64> {
    match fs::read_to_string(path) {
        Ok(text) => text
            .trim()
            .parse()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid playtime total")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e),
    }
}

impl Session {
    fn open(path: PathBuf) -> Self {
        let previous = read_total(&path).ok();
        Self {
            path,
            started: Instant::now(),
            previous: AtomicU64::new(previous.unwrap_or_default()),
            known: AtomicBool::new(previous.is_some()),
            saved: Mutex::new(0),
            clock: AtomicU64::new(0),
        }
    }

    /// Seconds since the start at `now`, and how many of them the PC was
    /// asleep: a silence of more than [`ASLEEP_SECS`] since the last beat
    /// counts as one beat's time.
    fn clock_at(&self, now: Instant) -> (u64, u64) {
        let elapsed = now.saturating_duration_since(self.started).as_secs();
        let clock = self.clock.load(Ordering::Acquire);
        let (beat, mut asleep) = (clock >> 32, clock & 0xffff_ffff);
        let silent = elapsed.saturating_sub(beat);
        if silent > ASLEEP_SECS {
            asleep += silent - BEAT_SECS;
        }
        (elapsed, asleep)
    }

    /// Seconds played at `now`, without the time the PC was asleep.
    fn played(&self, now: Instant) -> u64 {
        let (elapsed, asleep) = self.clock_at(now);
        elapsed.saturating_sub(asleep)
    }

    /// The waiting thread is awake at `now`. Only that thread calls this.
    fn beat(&self, now: Instant) {
        let (elapsed, asleep) = self.clock_at(now);
        // 32 bits of seconds are 136 years.
        self.clock.store((elapsed << 32) | (asleep & 0xffff_ffff), Ordering::Release);
    }

    fn minutes(&self, now: Instant) -> Minutes {
        let elapsed = self.played(now);
        Minutes {
            session: elapsed / 60,
            total: self.known.load(Ordering::Acquire).then(|| {
                self.previous
                    .load(Ordering::Relaxed)
                    .saturating_add(elapsed)
                    / 60
            }),
        }
    }

    fn save(&self, elapsed: u64) -> io::Result<()> {
        // Let two ordinary exits finish their writes, but do not wait for a
        // suspended peer or an in-flight checkpoint during forced shutdown.
        for _ in 0..3 {
            match self.try_save(elapsed) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5))
                }
                result => return result,
            }
        }
        self.try_save(elapsed)
    }

    fn try_save(&self, elapsed: u64) -> io::Result<()> {
        let mut saved = match self.saved.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return Err(io::ErrorKind::WouldBlock.into()),
        };
        if elapsed <= *saved {
            return Ok(());
        }
        // Keep concurrent launches from replacing each other's increments. A separate
        // lock file keeps its identity when the total is atomically replaced.
        let _lock = lock_total(&self.path, false)?;
        let total = read_total(&self.path)?.saturating_add(elapsed - *saved);
        let temp = self.path.with_extension("tmp");
        let mut file = File::create(&temp)?;
        writeln!(file, "{total}")?;
        file.sync_all()?;
        drop(file);
        fs::rename(temp, &self.path)?;
        self.previous
            .store(total.saturating_sub(elapsed), Ordering::Relaxed);
        self.known.store(true, Ordering::Release);
        *saved = elapsed;
        Ok(())
    }
}

pub(crate) fn lock_total(path: &Path, wait: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::ERROR_LOCK_VIOLATION;
        use windows_sys::Win32::Storage::FileSystem::{
            LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx,
        };
        // SAFETY: a synchronous file, offset zero and a live OVERLAPPED. Closing
        // the file releases this byte-range lock, including on process termination.
        let ok = unsafe {
            LockFileEx(
                file.as_raw_handle(),
                LOCKFILE_EXCLUSIVE_LOCK | if wait { 0 } else { LOCKFILE_FAIL_IMMEDIATELY },
                0,
                1,
                0,
                &mut std::mem::zeroed(),
            )
        };
        if ok == 0 {
            let e = io::Error::last_os_error();
            return Err(if e.raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32) {
                io::ErrorKind::WouldBlock.into()
            } else {
                e
            });
        }
    }
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        unsafe extern "C" {
            fn flock(fd: std::ffi::c_int, operation: std::ffi::c_int) -> std::ffi::c_int;
        }
        const LOCK_EX: i32 = 2;
        const LOCK_NB: i32 = 4;
        loop {
            // SAFETY: file owns the descriptor for the duration of the lock.
            if unsafe {
                flock(
                    file.as_raw_fd(),
                    if wait { LOCK_EX } else { LOCK_EX | LOCK_NB },
                )
            } == 0
            {
                break;
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
    Ok(file)
}

/// Track a successfully spawned title. The runner already waits for this thread;
/// a timed wait lets it checkpoint without a worker or work on a frame/input path.
#[cfg(windows)]
pub fn track<T>(main: &std::thread::JoinHandle<T>, path: PathBuf) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::{Foundation::WAIT_TIMEOUT, System::Threading::WaitForSingleObject};

    let _ = SESSION.set(Session::open(path));
    // SAFETY: the caller owns the join handle for this whole wait.
    while unsafe { WaitForSingleObject(main.as_raw_handle(), BEAT_SECS as u32 * 1000) }
        == WAIT_TIMEOUT
    {
        if let Some(s) = SESSION.get() {
            s.beat(Instant::now());
        }
        checkpoint();
    }
    checkpoint();
}

/// The title may exit the process directly without returning to the runner.
#[cfg(windows)]
pub(crate) fn checkpoint() {
    if let Some(s) = SESSION.get()
        && let Err(e) = s.save(s.played(Instant::now()))
    {
        tracing::warn!("playtime not saved: {e}");
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Minutes {
    pub session: u64,
    pub total: Option<u64>,
}

pub(crate) fn minutes(now: Instant) -> Option<Minutes> {
    Some(SESSION.get()?.minutes(now))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hours_asleep_are_not_played() {
        let session = Session::open(std::env::temp_dir().join("xiaohu-playtime-never-written.txt"));
        let at = |secs| session.started + Duration::from_secs(secs);
        session.beat(at(60));
        session.beat(at(120));
        assert_eq!(session.played(at(150)), 150);
        // Eight hours asleep; the game may be closed before the next beat.
        assert_eq!(session.played(at(28_905)), 180);
        session.beat(at(28_920));
        assert_eq!(session.played(at(28_920)), 180);
        assert_eq!(session.minutes(at(28_920)).session, 3);
        session.beat(at(28_980));
        assert_eq!(session.played(at(29_000)), 260);
        // A beat that is only a little late is play; a second sleep adds up.
        session.beat(at(29_065));
        assert_eq!(session.played(at(29_065)), 325);
        session.beat(at(40_000));
        assert_eq!(session.played(at(40_000)), 385);
    }

    #[cfg(windows)]
    #[test]
    fn concurrent_writers_keep_both_sessions() {
        let dir =
            std::env::temp_dir().join(format!("xiaohu-playtime-overlap-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("playtime.txt");
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for elapsed in [65, 37] {
                let session = Session::open(path.clone());
                let start = &start;
                scope.spawn(move || {
                    start.wait();
                    let deadline = Instant::now() + Duration::from_secs(2);
                    loop {
                        match session.save(elapsed) {
                            Err(e)
                                if e.kind() == io::ErrorKind::WouldBlock
                                    && Instant::now() < deadline =>
                            {
                                continue;
                            }
                            result => break result.unwrap(),
                        }
                    }
                });
            }
        });
        assert_eq!(read_total(&path).unwrap(), 102);
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_busy_checkpoint_cannot_hold_up_shutdown() {
        let dir = std::env::temp_dir().join(format!("xiaohu-playtime-busy-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("playtime.txt");
        let session = Session::open(path.clone());
        session.save(60).unwrap();
        let peer = lock_total(&path, false).unwrap();
        std::thread::scope(|scope| {
            let (send, recv) = std::sync::mpsc::channel();
            let session = &session;
            scope.spawn(move || {
                let _ = send.send(session.save(75));
            });
            let result = recv.recv_timeout(Duration::from_secs(2));
            drop(peer);
            assert_eq!(
                result.unwrap().unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
        });
        let in_flight = session.saved.lock().unwrap();
        assert_eq!(
            session.save(75).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(in_flight);
        assert_eq!(read_total(&path).unwrap(), 60);
        session.save(76).unwrap();
        assert_eq!(read_total(&path).unwrap(), 76);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn checkpoints_survive_restart_and_merge_only_unsaved_seconds() {
        let dir = std::env::temp_dir().join(format!("xiaohu-playtime-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("playtime.txt");
        let first = Session::open(path.clone());
        let overlap = Session::open(path.clone());
        first.save(60).unwrap();
        overlap.save(21).unwrap();
        first.save(60).unwrap();
        first.save(83).unwrap();
        assert_eq!(read_total(&path).unwrap(), 104);
        assert_eq!(first.previous.load(Ordering::Relaxed), 21);
        // A crash leaves an unfinished temporary file. Only the committed total counts.
        fs::write(path.with_extension("tmp"), "999").unwrap();
        let next = Session::open(path.clone());
        assert_eq!(next.previous.load(Ordering::Relaxed), 104);
        fs::write(&path, "broken").unwrap();
        let unreadable = Session::open(path.clone());
        let now = unreadable.started + Duration::from_secs(120);
        unreadable.beat(unreadable.started + Duration::from_secs(60));
        assert_eq!(
            unreadable.minutes(now),
            Minutes {
                session: 2,
                total: None
            }
        );
        assert!(unreadable.save(120).is_err());
        assert!(next.save(10).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "broken");
        fs::write(&path, "104\n").unwrap();
        next.save(12).unwrap();
        assert_eq!(read_total(&path).unwrap(), 116);
        unreadable.save(120).unwrap();
        assert_eq!(read_total(&path).unwrap(), 236);
        assert_eq!(
            unreadable.minutes(now),
            Minutes {
                session: 2,
                total: Some(3)
            }
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
