//! The photos of the in-game phone camera, as picture files of the player's own (`XIAOHU_PHONE_PHOTOS`).
//!
//! The title keeps each photo in a file of its own in its persistent storage, `GA<3 hex>_<number>`: a JPEG between its
//! own tags, not a file any viewer opens. Beside it, under the same number, goes a small square copy for its lists,
//! whose three digits have the bit 0x800; that one is left alone. This module looks on while the title writes such a
//! file (`modules::files`), takes a copy of the bytes as they go by, and has a thread of its own write the JPEG in them
//! into `Pictures\Grand Theft Auto VI\Phone photos`, under the date and the time.
//!
//! The title keeps 32 photos for each of its two characters and refuses the next. That stays: the story save lists
//! them, and an unchanged title copies that list into room for 32 without looking (0x28bde60). With the files here a
//! photo can be deleted in the game and nothing is lost.
//!
//! The title's file is never opened for writing, changed, renamed or removed here, and nothing the title does later is
//! followed: a photo deleted in the game stays in the player's folder. A picture that is there already (the title wrote
//! the same photo again) is not written twice, and no file is ever replaced.
//!
//! Where the player's folder is not there yet, or holds no `.jpg` yet, the photos the title kept before are written
//! into it too, once. If `Pictures` refuses, photos go into our own folder (`%LOCALAPPDATA%\victory\Phone photos`, or
//! under `XIAOHU_HOME`) for the rest of the run, and `Pictures` is tried again at the next start.
//!
//! The file, with every number in little endian (title build 1.0.2.1):
//!
//! | at | what |
//! |----|------|
//! | 0 | 0x170 bytes, the head of every save |
//! | 0x170 | length of the whole file |
//! | 0x174 | where the texts begin (three offsets) |
//! | 0x180 | `JPEG`, room for the picture, its length |
//! | 0x18c | the picture, then the rest of its room |
//! | then | `JSON`, `TITL`, `DESC`, each with its room, and `JEND` |

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Mutex, OnceLock};

use crate::modules::display::LocalTimestamp;

const TOTAL_AT: usize = 0x170;
const TAG_AT: usize = 0x180;
const ROOM_AT: usize = 0x184;
const USED_AT: usize = 0x188;
const PICTURE_AT: usize = 0x18c;
/// What follows the picture's room at the least: three tags with their rooms, and the last tag.
const TAIL: usize = 3 * 8 + 4;
/// Far above any photo of the title's (about 1 MiB); a file beyond it is none.
const LONGEST: usize = 32 << 20;

/// Left free on the drive in any case: the saves may be on the same one.
const KEEP_FREE: u64 = 64 << 20;
/// Photos that may wait for the drive.
const WAITING: usize = 8;
const FOLDER: &str = "Phone photos";

const UNREAD: u8 = 0;
const OFF: u8 = 1;
const ON: u8 = 2;
static SWITCH: AtomicU8 = AtomicU8::new(UNREAD);

fn on() -> bool {
    match SWITCH.load(Ordering::Acquire) {
        UNREAD => {
            let on = xiaohu_core::switch::asked_either("XIAOHU_PHONE_PHOTOS", "VICTORY_PHONE_PHOTOS")
                .unwrap_or(xiaohu_core::menu_defaults::PHONE_PHOTOS);
            let to = if on { ON } else { OFF };
            let _ = SWITCH.compare_exchange(UNREAD, to, Ordering::AcqRel, Ordering::Relaxed);
            SWITCH.load(Ordering::Acquire) == ON
        }
        now => now == ON,
    }
}

/// Turns it on or off, also while the title runs. On brings the photos the title has already, if the player's folder is
/// not there yet or holds no `.jpg` yet.
pub fn ask(wanted: bool) {
    let to = if wanted { ON } else { OFF };
    if SWITCH.swap(to, Ordering::AcqRel) == to {
        return;
    }
    if wanted {
        tracing::info!("phone photos: every photo is written as a picture file too (XIAOHU_PHONE_PHOTOS)");
        send(Job::Earlier);
    }
}

/// Whether the file is one of the title's photos by its name: `GA`, three hex digits, `_`, a number; and not the small
/// copy of one (0x800 in the three digits).
fn is_photo_name(name: &[u16]) -> bool {
    let digits = |s: &[u16], radix| {
        !s.is_empty() && s.iter().all(|&c| char::from_u32(c.into()).is_some_and(|c| c.is_digit(radix)))
    };
    let Some(rest) = name.strip_prefix(&[b'G', b'A'].map(u16::from)) else { return false };
    let Some((kind, rest)) = rest.split_at_checked(3) else { return false };
    let Some(number) = rest.strip_prefix(&[u16::from(b'_')]) else { return false };
    let number = number.strip_prefix(&[u16::from(b'-')]).unwrap_or(number);
    let small = kind[0] >= u16::from(b'8');
    digits(kind, 16) && digits(number, 10) && !small
}

/// The last part of a path as `modules::files` hands it to the host (NUL-terminated).
fn leaf(path: &[u16]) -> &[u16] {
    let path = path.strip_suffix(&[0]).unwrap_or(path);
    let at = path.iter().rposition(|&c| c == u16::from(b'\\') || c == u16::from(b'/'));
    &path[at.map_or(0, |at| at + 1)..]
}

/// A photo the title is writing now. It writes one at a time.
struct Taking {
    handle: usize,
    name: String,
    /// Where the next write goes that names no place.
    at: usize,
    bytes: Vec<u8>,
}

static TAKING: Mutex<Option<Taking>> = Mutex::new(None);
/// Its handle, or 0: what every other file's write is told apart by.
static HANDLE: AtomicUsize = AtomicUsize::new(0);

fn taking() -> std::sync::MutexGuard<'static, Option<Taking>> {
    TAKING.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title opened a file and got `handle`. `host` is the path on the host for a file on one of our drives.
#[inline]
pub(crate) fn opened(host: Option<&[u16]>, access: u32, handle: usize) {
    const WRITES: u32 = 0x4000_0000 | 0x1000_0000 | 0x2;
    // Windows gives a closed file's number out again.
    if handle == HANDLE.load(Ordering::Relaxed) && handle != 0 {
        begin(handle, None);
    }
    if let Some(path) = host
        && access & WRITES != 0
        && handle as isize > 0
        && is_photo_name(leaf(path))
        && on()
    {
        begin(handle, Some(leaf(path)));
    }
}

#[cold]
fn begin(handle: usize, name: Option<&[u16]>) {
    keeping_last_error(|| {
        let mut taking = taking();
        *taking = name.map(|name| Taking { handle, name: String::from_utf16_lossy(name), at: 0, bytes: Vec::new() });
        HANDLE.store(if name.is_some() { handle } else { 0 }, Ordering::Relaxed);
    });
}

/// Whether what is written to `handle` is a photo's.
#[inline]
pub(crate) fn watches(handle: usize) -> bool {
    handle != 0 && handle == HANDLE.load(Ordering::Relaxed)
}

/// The title wrote `bytes` to a file that [`watches`] knows, at `place` if it named one. `None`: the write failed.
#[cold]
pub(crate) fn wrote(handle: usize, bytes: Option<&[u8]>, place: Option<u64>) {
    keeping_last_error(|| {
        let mut slot = taking();
        let Some(taking) = slot.as_mut().filter(|t| t.handle == handle) else { return };
        let photo = match bytes.ok_or("the title could not write it").and_then(|bytes| taking.add(bytes, place)) {
            Ok(None) => return,
            Ok(Some(photo)) => Ok(photo),
            Err(why) => Err(why),
        };
        let name = std::mem::take(&mut taking.name);
        *slot = None;
        HANDLE.store(0, Ordering::Relaxed);
        drop(slot);
        match photo {
            Ok(picture) => send(Job::Photo { name, picture, taken: LocalTimestamp::now() }),
            Err(why) => tracing::warn!(photo = name, "phone photos: no picture file of this one: {why}"),
        }
    });
}

impl Taking {
    /// Adds what was written; the picture once the file is whole.
    fn add(&mut self, bytes: &[u8], place: Option<u64>) -> Result<Option<Vec<u8>>, &'static str> {
        let at = match place {
            Some(place) => usize::try_from(place).map_err(|_| "it is too long")?,
            None => self.at,
        };
        let end = at.checked_add(bytes.len()).filter(|&end| end <= LONGEST).ok_or("it is too long")?;
        if at > self.bytes.len() {
            return Err("it was written with a gap");
        }
        if end > self.bytes.len() {
            let more = end - self.bytes.len();
            self.bytes.try_reserve(more).map_err(|_| "there is no memory for it")?;
            self.bytes.resize(end, 0);
        }
        self.bytes[at..end].copy_from_slice(bytes);
        self.at = end;
        Ok(match look(&self.bytes) {
            Look::More => None,
            Look::Picture(picture) => Some(picture.to_vec()),
            Look::Other(why) => return Err(why),
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Look<'a> {
    /// The file goes on.
    More,
    Picture(&'a [u8]),
    /// Not a photo as we know them.
    Other(&'static str),
}

/// What the beginning of a file, or all of it, says.
fn look(file: &[u8]) -> Look<'_> {
    if file.len() < PICTURE_AT {
        return Look::More;
    }
    let number = |at: usize| u32::from_le_bytes([file[at], file[at + 1], file[at + 2], file[at + 3]]) as usize;
    if file[TAG_AT..ROOM_AT] != *b"JPEG" {
        return Look::Other("it holds no picture where photos have it");
    }
    let (total, room, used) = (number(TOTAL_AT), number(ROOM_AT), number(USED_AT));
    if total > LONGEST || room > total || total < PICTURE_AT + room + TAIL || used > room {
        return Look::Other("its lengths do not fit together");
    }
    if file.len() < total {
        return Look::More;
    }
    let picture = &file[PICTURE_AT..PICTURE_AT + used];
    if file[total - 4..total] != *b"JEND" {
        Look::Other("its end is not where it says")
    } else if !picture.starts_with(&[0xff, 0xd8, 0xff]) {
        Look::Other("its picture is no JPEG")
    } else {
        Look::Picture(picture)
    }
}

enum Job {
    /// The photos the title has from before.
    Earlier,
    Photo { name: String, picture: Vec<u8>, taken: LocalTimestamp },
}

/// Hands a job to the thread that writes. Never waits.
fn send(job: Job) {
    static WRITER: OnceLock<Option<SyncSender<Job>>> = OnceLock::new();
    let writer = WRITER.get_or_init(|| {
        let (send, jobs) = sync_channel(WAITING);
        match std::thread::Builder::new().name("phone-photos".into()).spawn(move || write_all(&jobs)) {
            Ok(_) => Some(send),
            Err(error) => {
                tracing::warn!(%error, "phone photos: no thread to write them");
                None
            }
        }
    });
    let Some(writer) = writer else { return };
    if let Err(TrySendError::Full(Job::Photo { name, .. }) | TrySendError::Disconnected(Job::Photo { name, .. })) =
        writer.try_send(job)
    {
        tracing::warn!(photo = name, "phone photos: no picture file of this one: too many wait for the drive");
    }
}

#[cfg(not(test))]
fn players_folder() -> Option<PathBuf> {
    crate::modules::display::picture_dir().map(|dir| dir.join(FOLDER))
}

/// No test writes among a player's pictures.
#[cfg(test)]
fn players_folder() -> Option<PathBuf> {
    Some(std::env::temp_dir().join(format!("xiaohu-{}-{}", FOLDER.replace(' ', "-"), std::process::id())))
}

/// Our own folder, used when `Pictures` refuses: `%LOCALAPPDATA%\victory\Phone photos` (or under `XIAOHU_HOME` /
/// `VICTORY_HOME`), beside `logs` and `victory-settings.txt`, never inside the saves.
#[cfg(not(test))]
fn own_folder(storage: &Path) -> Option<PathBuf> {
    xiaohu_core::config::home_dir()
        .ok()
        .or_else(|| {
            storage
                .parent()
                .and_then(Path::parent)
                .filter(|p| !p.as_os_str().is_empty())
                .map(Path::to_path_buf)
        })
        .map(|dir| dir.join(FOLDER))
}

/// No test writes into the player's profile.
#[cfg(test)]
fn own_folder(_storage: &Path) -> Option<PathBuf> {
    Some(std::env::temp_dir().join(format!("xiaohu-{}-own-{}", FOLDER.replace(' ', "-"), std::process::id())))
}

fn write_all(jobs: &Receiver<Job>) {
    let mut writer = Writer::new(players_folder(), None, std::process::id());
    for job in jobs {
        let storage = crate::runtime::title().storage;
        if writer.fallback.is_none() {
            writer.fallback = own_folder(&storage);
        }
        writer.handle(&storage, job);
    }
}

/// State of the photo writer for one run of the game.
///
/// Tries `primary` (`Pictures\Grand Theft Auto VI\Phone photos`) first; where it refuses (other than a full drive),
/// switches to `fallback` for the rest of this run. The next start of the game tries `primary` again.
struct Writer {
    primary: Option<PathBuf>,
    fallback: Option<PathBuf>,
    self_pid: u32,
    using_fallback: bool,
    swept_primary: bool,
    swept_fallback: bool,
    earlier_done: bool,
    failing: bool,
}

impl Writer {
    fn new(primary: Option<PathBuf>, fallback: Option<PathBuf>, self_pid: u32) -> Self {
        Self {
            primary,
            fallback,
            self_pid,
            using_fallback: false,
            swept_primary: false,
            swept_fallback: false,
            earlier_done: false,
            failing: false,
        }
    }

    fn active_dir(&self) -> Option<&Path> {
        if self.using_fallback {
            self.fallback.as_deref()
        } else {
            self.primary.as_deref()
        }
    }

    fn fallback_dir(&self) -> Option<&Path> {
        let fallback = self.fallback.as_deref()?;
        (self.primary.as_deref() != Some(fallback)).then_some(fallback)
    }

    fn sweep_once(&mut self, dir: &Path) {
        let swept = if self.using_fallback { &mut self.swept_fallback } else { &mut self.swept_primary };
        if !*swept {
            *swept = true;
            sweep_empty_parts(dir, self.self_pid);
        }
    }

    fn switch_to_fallback(&mut self, refused: &Path, error: &io::Error) -> bool {
        if self.using_fallback || error.kind() == io::ErrorKind::StorageFull {
            return false;
        }
        let Some(fallback) = self.fallback_dir() else {
            return false;
        };
        tracing::warn!(
            %error,
            "phone photos: cannot write into {}; writing into {} instead (Windows' \"Controlled folder access\" is a likely reason). Pictures will be tried again at the next start",
            refused.display(),
            fallback.display(),
        );
        self.using_fallback = true;
        true
    }

    /// One line for a drive that is full (or gone), however many photos follow; again after one that worked.
    fn say_failure(&mut self, what: &str, error: &io::Error) {
        if std::mem::replace(&mut self.failing, true) {
            return;
        }
        if error.kind() == io::ErrorKind::StorageFull {
            tracing::warn!(
                "phone photos: the drive with {what} is full. Photos are in the game alone until there is room"
            );
        } else {
            tracing::warn!(
                %error,
                "phone photos: cannot write into {what}. Photos are in the game alone until it works again"
            );
        }
    }

    fn handle(&mut self, storage: &Path, job: Job) {
        if !self.using_fallback && self.primary.is_none() {
            let error: io::Error = io::ErrorKind::NotFound.into();
            if let Some(fallback) = self.fallback_dir() {
                tracing::warn!(
                    %error,
                    "phone photos: the Pictures folder is unavailable; writing into {} instead. Pictures will be tried again at the next start",
                    fallback.display(),
                );
                self.using_fallback = true;
            } else {
                self.say_failure("the Pictures folder", &error);
                return;
            }
        }

        loop {
            let Some(dir) = self.active_dir().map(Path::to_path_buf) else {
                self.say_failure("the Pictures folder", &io::ErrorKind::NotFound.into());
                return;
            };
            self.sweep_once(&dir);

            if !self.earlier_done {
                if has_jpg(&dir) {
                    self.earlier_done = true;
                } else if !storage.as_os_str().is_empty() {
                    match copy_earlier(storage, &dir, &mut self.failing) {
                        Ok(()) => self.earlier_done = true,
                        Err(error) => {
                            if self.switch_to_fallback(&dir, &error) {
                                continue;
                            }
                            self.say_failure(&dir.display().to_string(), &error);
                            return;
                        }
                    }
                }
            }

            let Job::Photo { ref name, ref picture, taken } = job else {
                return;
            };

            match keep_logged(&dir, name, picture, taken, None, &mut self.failing) {
                Ok(()) => return,
                Err(error) => {
                    if self.switch_to_fallback(&dir, &error) {
                        continue;
                    }
                    self.say_failure(&dir.display().to_string(), &error);
                    return;
                }
            }
        }
    }
}

/// Whether `dir` already holds at least one `.jpg` file.
fn has_jpg(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else { return false };
    entries.flatten().any(|entry| {
        entry.path().extension().is_some_and(|e| e.eq_ignore_ascii_case("jpg"))
            && entry.metadata().is_ok_and(|about| about.is_file())
    })
}

/// The process id in a `.part` file name of ours (`YYYY-MM-DD_HH-MM-SS.<pid>.part`).
fn part_pid(name: &str) -> Option<u32> {
    let rest = name.strip_suffix(".part")?;
    let (stem, pid) = rest.rsplit_once('.')?;
    let b = stem.as_bytes();
    if b.len() != 19
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'_'
        || b[13] != b'-'
        || b[16] != b'-'
    {
        return None;
    }
    let two = |i: usize| {
        (b[i].is_ascii_digit() && b[i + 1].is_ascii_digit())
            .then(|| (b[i] - b'0') * 10 + (b[i + 1] - b'0'))
    };
    let valid_date = b[0..4].iter().all(u8::is_ascii_digit)
        && two(5).is_some_and(|m| (1..=12).contains(&m))
        && two(8).is_some_and(|d| (1..=31).contains(&d))
        && two(11).is_some_and(|h| h <= 23)
        && two(14).is_some_and(|m| m <= 59)
        && two(17).is_some_and(|s| s <= 59);
    if !valid_date || pid.is_empty() || pid.starts_with('0') || !pid.as_bytes().iter().all(u8::is_ascii_digit) {
        return None;
    }
    pid.parse().ok()
}

/// Removes leftover empty `.part` files of ours from other processes (`YYYY-MM-DD_HH-MM-SS.<pid>.part`, 0 bytes).
fn sweep_empty_parts(dir: &Path, self_pid: u32) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(part_pid) else { continue };
        if pid == self_pid {
            continue;
        }
        let path = entry.path();
        if std::fs::symlink_metadata(&path).is_ok_and(|about| about.is_file() && about.len() == 0)
            && std::fs::remove_file(&path).is_ok()
        {
            tracing::debug!(path = %path.display(), "phone photos: removed leftover empty .part");
        }
    }
}

/// Writes the photos in the title's `storage` into `dir`. They are only read.
fn copy_earlier(storage: &Path, dir: &Path, failing: &mut bool) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    if storage.as_os_str().is_empty() {
        return Ok(());
    }
    let Ok(entries) = std::fs::read_dir(storage) else { return Ok(()) };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Ok(about) = entry.metadata() else { continue };
        let wide: Vec<u16> = name.encode_wide().collect();
        if !about.is_file() || about.len() > LONGEST as u64 || !is_photo_name(&wide) {
            continue;
        }
        let Ok(file) = std::fs::read(entry.path()) else { continue };
        let (Look::Picture(picture), Ok(when)) = (look(&file), about.modified()) else { continue };
        let taken = LocalTimestamp::of(when).unwrap_or_else(LocalTimestamp::now);
        keep_logged(dir, &name.to_string_lossy(), picture, taken, Some(when), failing)?;
    }
    Ok(())
}

#[cfg(test)]
fn earlier(storage: &Path, dir: &Path) {
    let mut failing = false;
    let _ = copy_earlier(storage, dir, &mut failing);
}

fn keep_logged(
    dir: &Path,
    name: &str,
    picture: &[u8],
    taken: LocalTimestamp,
    when: Option<std::time::SystemTime>,
    failing: &mut bool,
) -> io::Result<()> {
    let kept = keep(dir, &taken.format_stem(), picture, when)?;
    *failing = false;
    match kept {
        Kept::New(path) => {
            tracing::info!(photo = name, bytes = picture.len(), path = %path.display(), "phone photos: written");
        }
        Kept::Before(path) => {
            tracing::debug!(photo = name, path = %path.display(), "phone photos: there already");
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum Kept {
    New(PathBuf),
    Before(PathBuf),
}

/// Writes `picture` into `dir` as `<stem>.jpg`, or `<stem>_1.jpg` and so on where that is taken. It has that name only
/// once it is whole.
fn keep(dir: &Path, stem: &str, picture: &[u8], when: Option<std::time::SystemTime>) -> io::Result<Kept> {
    keep_with(dir, stem, picture, when, xiaohu_core::host_files::free_bytes)
}

fn keep_with(
    dir: &Path,
    stem: &str,
    picture: &[u8],
    when: Option<std::time::SystemTime>,
    free: impl FnOnce(&Path) -> Option<u64>,
) -> io::Result<Kept> {
    if let Some(path) = same_picture(dir, picture) {
        return Ok(Kept::Before(path));
    }
    std::fs::create_dir_all(dir)?;
    if free(dir).is_some_and(|free| free < picture.len() as u64 + KEEP_FREE) {
        return Err(io::ErrorKind::StorageFull.into());
    }
    // One writer in the process, and the name says which process.
    let part = dir.join(format!("{stem}.{}.part", std::process::id()));
    let written = write_whole(&part, picture, when).and_then(|()| name_it(&part, dir, stem));
    if written.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    written.map(Kept::New)
}

fn write_whole(path: &Path, bytes: &[u8], when: Option<std::time::SystemTime>) -> io::Result<()> {
    let mut file = std::fs::File::create(path)?;
    file.write_all(bytes)?;
    if let Some(when) = when {
        let _ = file.set_modified(when);
    }
    file.sync_all()
}

/// Gives `part` the first name of the photo's that is free.
fn name_it(part: &Path, dir: &Path, stem: &str) -> io::Result<PathBuf> {
    for n in 0..10_000 {
        let path = dir.join(if n == 0 { format!("{stem}.jpg") } else { format!("{stem}_{n}.jpg") });
        match rename_new(part, &path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            // A folder of that name is refused with another word.
            Err(_) if path.exists() => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// Renames a file and refuses, in the same step, where the new name is taken (`std::fs::rename` replaces).
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let wide = |path: &Path| -> Vec<u16> { path.as_os_str().encode_wide().chain([0]).collect() };
    let (from, to) = (wide(from), wide(to));
    // SAFETY: two NUL-terminated paths that outlive the call.
    let done = unsafe { windows_sys::Win32::Storage::FileSystem::MoveFileExW(from.as_ptr(), to.as_ptr(), 0) };
    if done == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// The file in `dir` that holds exactly this picture.
fn same_picture(dir: &Path, picture: &[u8]) -> Option<PathBuf> {
    std::fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
        let about = entry.metadata().ok()?;
        let path = entry.path();
        let same = about.is_file()
            && about.len() == picture.len() as u64
            && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("jpg"))
            && std::fs::read(&path).is_ok_and(|bytes| bytes == picture);
        same.then_some(path)
    })
}

/// The title reads the error of its own call after we have looked on.
fn keeping_last_error(work: impl FnOnce()) {
    use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
    // SAFETY: no preconditions.
    let error = unsafe { GetLastError() };
    work();
    // SAFETY: as above.
    unsafe { SetLastError(error) };
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOM: usize = 0x4000;

    fn jpeg(len: usize, seed: u8) -> Vec<u8> {
        let mut bytes = vec![0xff, 0xd8, 0xff, 0xe0];
        bytes.extend((4..len - 2).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)));
        bytes.extend([0xff, 0xd9]);
        bytes
    }

    /// A photo as the title lays it out.
    fn photo(picture: &[u8]) -> Vec<u8> {
        let (json, title, about) = (0xc00_u32, 0x100_u32, 0x100_u32);
        let room = ROOM as u32;
        let mut file = vec![0u8; TOTAL_AT];
        file[8] = 5;
        let word = |file: &mut Vec<u8>, v: u32| file.extend(v.to_le_bytes());
        word(&mut file, room + json + title + about + 0x1a8);
        word(&mut file, room + 0x18c);
        word(&mut file, room + json + 0x194);
        word(&mut file, room + json + title + 0x19c);
        file.extend(b"JPEG");
        word(&mut file, room);
        word(&mut file, picture.len() as u32);
        file.extend(picture);
        file.resize(PICTURE_AT + ROOM, 0);
        for (tag, len) in [(b"JSON", json), (b"TITL", title), (b"DESC", about)] {
            file.extend(tag);
            word(&mut file, len);
            file.resize(file.len() + len as usize, 0);
        }
        file.extend(b"JEND");
        file
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("xiaohu-phone-photos-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn files(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    fn stamp(second: u16) -> LocalTimestamp {
        LocalTimestamp { year: 2026, month: 12, day: 26, hour: 13, minute: 45, second }
    }

    #[test]
    fn only_the_titles_photos_go_by_their_name() {
        for yes in ["GA411_0", "GA412_12", "GA7ff_2147483647", "GA00a_-1"] {
            assert!(is_photo_name(&wide(yes)), "{yes}");
        }
        for no in [
            "", "GA", "GA_", "GA000", "GA000_", "GA000_-", "GA00_1", "GA0000_1", "GA00g_1", "GA000_1a", "GA000_1.bak",
            "ga000_1", "SARC0000", "settings.xml", "GAME000_1", "GA000-1",
            // The small copies.
            "GA811_0", "GA812_12", "GAfff_1", "GAA00_1", "GAa00_1",
        ] {
            assert!(!is_photo_name(&wide(no)), "{no}");
        }
        for path in ["C:\\d\\storage\\GA411_7\0", "\\\\?\\C:\\d\\GA411_7\0", "C:/d/GA411_7", "GA411_7"] {
            assert_eq!(leaf(&wide(path)), wide("GA411_7"), "{path}");
        }
    }

    #[test]
    fn a_photo_gives_its_picture_and_nothing_else_does() {
        let picture = jpeg(3000, 1);
        let whole = photo(&picture);
        assert_eq!(whole.len(), ROOM + 0xc00 + 0x100 + 0x100 + 0x1a8);
        assert_eq!(look(&whole), Look::Picture(&picture));
        // Every beginning of it is only a beginning.
        for len in [0, 1, TOTAL_AT, PICTURE_AT - 1, PICTURE_AT, PICTURE_AT + 3000, whole.len() - 1] {
            assert_eq!(look(&whole[..len]), Look::More, "{len}");
        }
        let changed = |at: usize, bytes: &[u8]| {
            let mut file = whole.clone();
            file[at..at + bytes.len()].copy_from_slice(bytes);
            matches!(look(&file), Look::Other(_))
        };
        assert!(changed(TAG_AT, b"JPGE"));
        assert!(changed(PICTURE_AT, b"\x89PNG"));
        assert!(changed(whole.len() - 4, b"JOIN"));
        for wrong in [0, 0x1a8, u32::MAX, 0x7fff_ffff] {
            assert!(changed(TOTAL_AT, &wrong.to_le_bytes()), "{wrong:#x}");
        }
        for wrong in [u32::MAX, 0x7fff_ffff, whole.len() as u32] {
            assert!(changed(ROOM_AT, &wrong.to_le_bytes()), "{wrong:#x}");
        }
        for wrong in [u32::MAX, ROOM as u32 + 1, 0] {
            assert!(changed(USED_AT, &wrong.to_le_bytes()), "{wrong:#x}");
        }
        // Another save of the title's.
        assert!(matches!(look(&[7; 4096]), Look::Other(_)));
    }

    #[test]
    fn a_photo_written_in_pieces_is_the_same_photo() {
        let picture = jpeg(9000, 2);
        let whole = photo(&picture);
        let new = || Taking { handle: 4, name: String::new(), at: 0, bytes: Vec::new() };
        for piece in [1000, 4096, whole.len()] {
            for placed in [false, true] {
                let mut taking = new();
                let mut got = None;
                for (i, bytes) in whole.chunks(piece).enumerate() {
                    assert!(got.is_none(), "whole before its last piece");
                    got = taking.add(bytes, placed.then_some((i * piece) as u64)).unwrap();
                }
                assert_eq!(got.as_deref(), Some(&picture[..]), "{piece} {placed}");
            }
        }
        // The head again, after the rest of the file: the later bytes count.
        let mut taking = new();
        let mut early = whole.clone();
        early[TOTAL_AT..TOTAL_AT + 4].copy_from_slice(&(whole.len() as u32 + 1).to_le_bytes());
        assert_eq!(taking.add(&early, None), Ok(None));
        assert_eq!(taking.add(&whole[..PICTURE_AT], Some(0)), Ok(Some(picture)));
        assert!(new().add(&whole, Some(1)).is_err());
        assert!(new().add(&whole, Some(u64::MAX)).is_err());
        assert!(new().add(&whole, Some(LONGEST as u64)).is_err());
    }

    #[test]
    fn no_file_is_replaced_and_no_picture_is_there_twice() {
        let dir = scratch("names").join("not there yet");
        let stem = stamp(10).format_stem();
        let (a, b, c) = (jpeg(500, 1), jpeg(500, 2), jpeg(700, 3));
        assert_eq!(keep(&dir, &stem, &a, None).unwrap(), Kept::New(dir.join("2026-12-26_13-45-10.jpg")));
        assert_eq!(keep(&dir, &stem, &b, None).unwrap(), Kept::New(dir.join("2026-12-26_13-45-10_1.jpg")));
        // The same photo written again, later.
        let again = keep(&dir, &stamp(59).format_stem(), &a, None).unwrap();
        assert_eq!(again, Kept::Before(dir.join("2026-12-26_13-45-10.jpg")));
        // What a player has put there is left alone, a folder too.
        std::fs::write(dir.join("2026-12-26_13-45-11.jpg"), b"mine").unwrap();
        std::fs::create_dir(dir.join("2026-12-26_13-45-11_1.jpg")).unwrap();
        let next = keep(&dir, &stamp(11).format_stem(), &c, None).unwrap();
        assert_eq!(next, Kept::New(dir.join("2026-12-26_13-45-11_2.jpg")));
        assert_eq!(std::fs::read(dir.join("2026-12-26_13-45-11.jpg")).unwrap(), b"mine");
        assert_eq!(std::fs::read(dir.join("2026-12-26_13-45-10.jpg")).unwrap(), a);
        assert_eq!(std::fs::read(dir.join("2026-12-26_13-45-10_1.jpg")).unwrap(), b);
        assert_eq!(std::fs::read(dir.join("2026-12-26_13-45-11_2.jpg")).unwrap(), c);
        assert_eq!(files(&dir).len(), 5, "nothing half written is left");
        std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_full_drive_gets_nothing_and_leaves_nothing() {
        let dir = scratch("full");
        let picture = jpeg(500, 1);
        let full = keep_with(&dir, "a", &picture, None, |_| Some(KEEP_FREE + 499)).unwrap_err();
        assert_eq!(full.kind(), io::ErrorKind::StorageFull);
        assert!(files(&dir).is_empty());
        for free in [Some(KEEP_FREE + 500), None] {
            let _ = std::fs::remove_file(dir.join("a.jpg"));
            assert_eq!(keep_with(&dir, "a", &picture, None, |_| free).unwrap(), Kept::New(dir.join("a.jpg")));
        }
        // A folder that cannot be made is an error too, and no end.
        assert!(keep(&dir.join("a.jpg").join("below a file"), "a", &jpeg(501, 1), None).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn earlier_photos_are_copied_and_the_titles_files_stay_as_they_are() {
        let root = scratch("earlier");
        let (storage, dir) = (root.join("storage"), root.join("pictures"));
        std::fs::create_dir_all(storage.join("GA411_9")).unwrap();
        let (a, b) = (jpeg(900, 1), jpeg(901, 2));
        for (name, bytes) in [
            ("GA411_1", photo(&a)),
            ("GA411_2", photo(&b)),
            ("GA411_3", photo(&a)[..5000].to_vec()),
            ("GA411_4", vec![1; 9000]),
            ("GA811_1", photo(&jpeg(903, 4))),
            ("other", photo(&jpeg(902, 3))),
        ] {
            std::fs::write(storage.join(name), bytes).unwrap();
        }
        let before: Vec<_> = files(&storage);
        earlier(&storage, &dir);
        earlier(&storage, &dir);
        let mut got: Vec<_> = files(&dir).iter().map(|n| std::fs::read(dir.join(n)).unwrap()).collect();
        got.sort_by_key(Vec::len);
        assert_eq!(got, [a.clone(), b]);
        assert_eq!(files(&storage), before);
        assert_eq!(std::fs::read(storage.join("GA411_1")).unwrap(), photo(&a));
        // A photo deleted in the game: its picture stays.
        std::fs::remove_file(storage.join("GA411_1")).unwrap();
        earlier(&storage, &dir);
        assert_eq!(files(&dir).len(), 2);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// The title writes one photo at a time, and so must the tests.
    static ONE: Mutex<()> = Mutex::new(());

    #[test]
    fn a_photo_the_title_saves_is_a_picture_of_the_players_and_outlives_it() {
        use crate::modules::files::{CreateFileW, DeleteFileW, WriteFile, mount};
        use windows_sys::Win32::Foundation::CloseHandle;

        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        SWITCH.store(ON, Ordering::Release);
        let storage = scratch("saved");
        let drive = mount(&storage).expect("a free drive letter");
        let dir = players_folder().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let mut done = 0u32;
        // The title's own calls: everything at once, in the pieces of its stream, and at places it names.
        for (n, piece) in [(1_u8, usize::MAX), (2, 4096), (3, 1000)] {
            let picture = jpeg(6000, n);
            let whole = photo(&picture);
            let path = wide(&format!("{drive}:\\/GA411_{n}\0"));
            let null = std::ptr::null_mut();
            let file = CreateFileW(path.as_ptr(), 0xc000_0000, 3, null, 2, 0x80, null);
            assert!(file as isize > 0);
            for (i, bytes) in whole.chunks(piece.min(whole.len())).enumerate() {
                let mut at = windows_sys::Win32::System::IO::OVERLAPPED::default();
                at.Anonymous.Anonymous.Offset = (i * piece.min(whole.len())) as u32;
                let named = if n == 3 { (&raw mut at).cast() } else { null };
                assert_ne!(WriteFile(file, bytes.as_ptr(), bytes.len() as u32, &mut done, named), 0);
                assert_eq!(done as usize, bytes.len());
            }
            // SAFETY: the handle above.
            unsafe { CloseHandle(file) };
            // The title's file is as it wrote it.
            assert_eq!(std::fs::read(storage.join(format!("GA411_{n}"))).unwrap(), whole);
            let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while same_picture(&dir, &picture).is_none() {
                assert!(std::time::Instant::now() < until, "no picture of photo {n}");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            // Deleted in the game.
            assert_ne!(DeleteFileW(path.as_ptr()), 0);
            assert!(same_picture(&dir, &picture).is_some());
        }
        // Another file of the title's on that drive, and the small copy of a photo.
        let small = photo(&jpeg(700, 9));
        for (name, bytes) in [("settings.xml", &b"abc"[..]), ("GA811_1", &small)] {
            let path = wide(&format!("{drive}:\\{name}\0"));
            let null = std::ptr::null_mut();
            let file = CreateFileW(path.as_ptr(), 0xc000_0000, 3, null, 2, 0x80, null);
            assert!(!watches(file as usize), "{name}");
            assert_ne!(WriteFile(file, bytes.as_ptr(), bytes.len() as u32, &mut done, null), 0);
            // SAFETY: the handle above.
            unsafe { CloseHandle(file) };
            assert_eq!(std::fs::read(storage.join(name)).unwrap(), bytes);
        }
        assert_eq!(files(&dir).len(), 3);
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&storage).unwrap();
    }

    #[test]
    fn a_files_date_is_the_players_time() {
        let now = LocalTimestamp::of(std::time::SystemTime::now()).unwrap();
        let clock = LocalTimestamp::now();
        // The same but for the seconds between the two, at a full hour at worst the hour before.
        assert!(now.format_stem() <= clock.format_stem());
        let minutes = |t: LocalTimestamp| i32::from(t.hour) * 60 + i32::from(t.minute);
        assert!([0, 1].contains(&(minutes(clock) - minutes(now)).rem_euclid(24 * 60)));
        assert_eq!(LocalTimestamp::of(std::time::UNIX_EPOCH - std::time::Duration::from_secs(1)), None);
    }

    #[test]
    fn a_file_number_given_out_again_is_no_photo() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        SWITCH.store(ON, Ordering::Release);
        const GENERIC_WRITE: u32 = 0x4000_0000;
        const GENERIC_READ: u32 = 0x8000_0000;
        let path = wide("C:\\nowhere\\GA411_7\0");
        // Reading a photo, a failed open and a path of the host's own are not looked at.
        opened(Some(&path), GENERIC_READ, 0x1234);
        opened(Some(&path), GENERIC_WRITE, usize::MAX);
        opened(None, GENERIC_WRITE, 0x1234);
        assert!(!watches(0x1234) && !watches(usize::MAX) && !watches(0));
        opened(Some(&path), GENERIC_READ | GENERIC_WRITE, 0x1234);
        assert!(watches(0x1234) && !watches(0x1238));
        wrote(0x1234, Some(&[0; 16]), None);
        assert_eq!(taking().as_ref().map(|t| (t.name.clone(), t.bytes.len())), Some(("GA411_7".into(), 16)));
        // Closed without being whole, and the number is another file's now.
        opened(None, GENERIC_WRITE, 0x1234);
        assert!(!watches(0x1234) && taking().is_none());
        // A write that failed ends it; the error stays the title's.
        opened(Some(&path), GENERIC_WRITE, 0x1234);
        // SAFETY: no preconditions.
        unsafe { windows_sys::Win32::Foundation::SetLastError(112) };
        wrote(0x1234, None, None);
        // SAFETY: as above.
        assert_eq!(unsafe { windows_sys::Win32::Foundation::GetLastError() }, 112);
        assert!(!watches(0x1234));
    }

    struct WarnCollector(std::sync::Arc<Mutex<Vec<String>>>);

    impl tracing::Subscriber for WarnCollector {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() <= tracing::Level::WARN
        }

        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            if event.metadata().level() != &tracing::Level::WARN {
                return;
            }
            struct Fields(String);
            impl tracing::field::Visit for Fields {
                fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                    use std::fmt::Write as _;
                    let _ = write!(self.0, "{}={value:?} ", field.name());
                }
            }
            let mut fields = Fields(String::new());
            event.record(&mut fields);
            self.0.lock().unwrap_or_else(|e| e.into_inner()).push(fields.0);
        }

        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    fn past_stamp(second: u16) -> LocalTimestamp {
        LocalTimestamp { year: 2025, month: 6, day: 15, hour: 12, minute: 30, second }
    }

    #[test]
    fn when_pictures_refuses_photos_go_to_our_own_folder_and_next_start_tries_pictures_again() {
        let root = scratch("fallback");
        let storage = root.join("storage");
        std::fs::create_dir_all(&storage).unwrap();
        let (old, new1, new2) = (jpeg(600, 1), jpeg(601, 2), jpeg(602, 3));
        std::fs::write(storage.join("GA411_1"), photo(&old)).unwrap();
        // A file standing where the folder's parent should be refuses creation.
        let blocker = root.join("blocked");
        std::fs::write(&blocker, b"not a folder").unwrap();
        let primary = blocker.join(FOLDER);
        let fallback = root.join("own").join(FOLDER);

        let warnings = std::sync::Arc::new(Mutex::new(Vec::new()));
        tracing::subscriber::with_default(WarnCollector(std::sync::Arc::clone(&warnings)), || {
            let mut writer = Writer::new(Some(primary.clone()), Some(fallback.clone()), std::process::id());
            writer.handle(&storage, Job::Earlier);
            writer.handle(&storage, Job::Photo { name: "GA411_2".into(), picture: new1.clone(), taken: past_stamp(10) });
            writer.handle(&storage, Job::Photo { name: "GA411_3".into(), picture: new2.clone(), taken: past_stamp(11) });
        });

        assert_eq!(files(&fallback).len(), 3, "only whole .jpg files");
        assert!(same_picture(&fallback, &old).is_some());
        assert_eq!(std::fs::read(fallback.join("2025-06-15_12-30-10.jpg")).unwrap(), new1);
        assert_eq!(std::fs::read(fallback.join("2025-06-15_12-30-11.jpg")).unwrap(), new2);
        let logged = warnings.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(logged.len(), 1, "logged once per run: {logged:?}");
        assert!(logged[0].contains(&primary.display().to_string()), "{}", logged[0]);
        assert!(logged[0].contains(&fallback.display().to_string()), "{}", logged[0]);
        assert!(logged[0].contains("Controlled folder access"), "{}", logged[0]);
        assert!(logged[0].contains("os error"), "{}", logged[0]);

        // Also when the folder exists, but creating our .part file in it is refused.
        let existing = root.join("exists");
        std::fs::create_dir_all(existing.join(format!("2025-06-15_12-30-12.{}.part", std::process::id()))).unwrap();
        let fallback2 = root.join("own2").join(FOLDER);
        let mut writer2 = Writer::new(Some(existing), Some(fallback2.clone()), std::process::id());
        writer2.handle(&PathBuf::new(), Job::Photo { name: "GA411_4".into(), picture: new1.clone(), taken: past_stamp(12) });
        assert_eq!(std::fs::read(fallback2.join("2025-06-15_12-30-12.jpg")).unwrap(), new1);

        // Next start of the game tries Pictures again.
        std::fs::remove_file(&blocker).unwrap();
        let mut next_run = Writer::new(Some(primary.clone()), Some(fallback), std::process::id());
        next_run.handle(&PathBuf::new(), Job::Photo { name: "GA411_5".into(), picture: new2.clone(), taken: past_stamp(15) });
        assert_eq!(std::fs::read(primary.join("2025-06-15_12-30-15.jpg")).unwrap(), new2);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn earlier_photos_are_brought_into_an_empty_folder_but_deleted_ones_never_return() {
        let root = scratch("empty-folder");
        let (storage, dir) = (root.join("storage"), root.join("pictures"));
        std::fs::create_dir_all(&storage).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        // Neither another file nor a folder ending in .jpg counts as a photo.
        std::fs::write(dir.join("readme.txt"), b"keep").unwrap();
        std::fs::create_dir(dir.join("folder.jpg")).unwrap();
        let (a, b, c, d) = (jpeg(700, 1), jpeg(701, 2), jpeg(702, 3), jpeg(703, 4));
        std::fs::write(storage.join("GA411_1"), photo(&a)).unwrap();
        std::fs::write(storage.join("GA411_2"), photo(&b)).unwrap();

        let mut first = Writer::new(Some(dir.clone()), None, std::process::id());
        first.handle(&storage, Job::Earlier);
        let path_a = same_picture(&dir, &a).expect("a copied into existing empty folder");
        assert!(same_picture(&dir, &b).is_some());

        // The player deletes a after the first time; neither a restart nor a new photo brings it back.
        std::fs::remove_file(&path_a).unwrap();
        let mut next_run = Writer::new(Some(dir.clone()), None, std::process::id());
        next_run.handle(&storage, Job::Earlier);
        next_run.handle(&storage, Job::Photo { name: "GA411_3".into(), picture: c.clone(), taken: past_stamp(20) });
        assert!(same_picture(&dir, &a).is_none());
        assert!(same_picture(&dir, &b).is_some());
        assert!(same_picture(&dir, &c).is_some());

        // Deleting every remaining .jpg during the run does not bring old ones back either.
        std::fs::remove_file(same_picture(&dir, &b).unwrap()).unwrap();
        std::fs::remove_file(same_picture(&dir, &c).unwrap()).unwrap();
        next_run.handle(&storage, Job::Photo { name: "GA411_4".into(), picture: d.clone(), taken: past_stamp(21) });
        assert!(same_picture(&dir, &a).is_none());
        assert!(same_picture(&dir, &b).is_none());
        assert!(same_picture(&dir, &c).is_none());
        assert!(same_picture(&dir, &d).is_some());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn only_our_leftover_empty_part_files_from_other_processes_are_removed_at_first_use() {
        let root = scratch("parts");
        let dir = root.join("pictures");
        std::fs::create_dir_all(&dir).unwrap();
        let self_pid = 4242_u32;

        let remove = ["2026-12-26_13-45-10.9999.part", "2025-01-01_00-00-00.1.part"];
        let keep_empty = [
            "2026-12-26_13-45-10.4242.part",
            "2026-12-26_13-45-13.9999.PART",
            "2026-12-26_13-45-10.0.part",
            "2026-12-26_13-45-10.0999.part",
            "2026-12-26_13-45-10.part",
            "2026-12-26_13-45-10_1.9999.part",
            "2026-13-26_13-45-10.9999.part",
            "not-ours.9999.part",
            "2026-12-26_13-45-10.jpg",
        ];
        for name in remove.iter().chain(&keep_empty) {
            std::fs::write(dir.join(name), b"").unwrap();
        }
        let non_empty = "2026-12-26_13-45-11.9999.part";
        std::fs::write(dir.join(non_empty), b"x").unwrap();
        let part_dir = "2026-12-26_13-45-12.9999.part";
        std::fs::create_dir(dir.join(part_dir)).unwrap();

        let mut writer = Writer::new(Some(dir.clone()), None, self_pid);
        writer.handle(&PathBuf::new(), Job::Earlier);

        for name in remove {
            assert!(!dir.join(name).exists(), "{name} should be removed");
        }
        for name in keep_empty {
            assert!(dir.join(name).exists(), "{name} must stay");
        }
        assert_eq!(std::fs::read(dir.join(non_empty)).unwrap(), b"x");
        assert!(dir.join(part_dir).is_dir());

        // Only at first use, not on later jobs.
        let later = "2026-12-26_13-45-15.8888.part";
        std::fs::write(dir.join(later), b"").unwrap();
        writer.handle(&PathBuf::new(), Job::Earlier);
        assert!(dir.join(later).exists());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
