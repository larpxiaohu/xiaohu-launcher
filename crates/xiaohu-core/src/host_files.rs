//! The player's files, as Windows and the programs beside us leave them: held
//! for a moment by a virus scanner or a sync program, marked read-only by the
//! medium they were copied from, or in a folder with a long path.

use std::io;
use std::path::Path;

const ACCESS_DENIED: i32 = 5;
const SHARING_VIOLATION: i32 = 32;
const LOCK_VIOLATION: i32 = 33;

/// The pauses of [`read_held`] where somebody waits for the answer: 62 ms in all.
pub const SHORT_WAITS_MS: &[u64] = &[2, 4, 8, 16, 32];
/// The same at a start, where a file given up on costs its choices for the whole
/// session: half a second in all.
pub const START_WAITS_MS: &[u64] = &[2, 4, 8, 16, 32, 64, 128, 256];

/// Reads a file, asking again after each of `waits_ms` while another program
/// holds it. Every other error (a missing file above all) comes back at once.
pub fn read_held(path: &Path, waits_ms: &[u64]) -> io::Result<Vec<u8>> {
    let mut waits = waits_ms.iter();
    loop {
        match std::fs::read(path) {
            Err(e) if held(&e) => {
                let Some(&ms) = waits.next() else {
                    return Err(e);
                };
                std::thread::sleep(std::time::Duration::from_millis(ms));
            }
            done => return done,
        }
    }
}

fn held(error: &io::Error) -> bool {
    cfg!(windows)
        && matches!(
            error.raw_os_error(),
            Some(ACCESS_DENIED | SHARING_VIOLATION | LOCK_VIOLATION)
        )
}

/// Copies a file without its read-only mark. Windows copies the mark too, and
/// such a copy can be neither flushed nor written again. Fails only as the copy does.
///
/// `to` can be there already, from a try before this one: where its mark could not
/// be taken then it is now, or Windows would refuse every further copy over it.
pub fn copy_writable(from: &Path, to: &Path) -> io::Result<u64> {
    let _ = clear_read_only(to);
    let bytes = std::fs::copy(from, to)?;
    if let Err(e) = clear_read_only(to) {
        tracing::warn!(error = %e, "a copied file keeps its read-only mark");
    }
    Ok(bytes)
}

/// `std::fs::remove_dir_all`, also for read-only files on a drive that is not
/// NTFS. On NTFS the standard library deletes them; FAT32 and exFAT lack the call
/// it does that with, and there one such file kept the whole folder.
pub fn remove_dir_all(dir: &Path) -> io::Result<()> {
    remove_with(dir, |dir| std::fs::remove_dir_all(dir))
}

fn remove_with(dir: &Path, remove: impl Fn(&Path) -> io::Result<()>) -> io::Result<()> {
    match remove(dir) {
        Err(e) if cfg!(windows) && e.raw_os_error() == Some(ACCESS_DENIED) && clear_below(dir) => {
            remove(dir)
        }
        done => done,
    }
}

/// Takes the read-only mark from `dir` and all below it; whether there was one.
/// A link is passed by: what it leads to is not deleted with it.
fn clear_below(dir: &Path) -> bool {
    if !std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir()) {
        return false;
    }
    let mut any = clear_read_only(dir).unwrap_or(false);
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        any |= match entry.file_type() {
            Ok(kind) if kind.is_dir() => clear_below(&entry.path()),
            Ok(kind) if kind.is_file() => clear_read_only(&entry.path()).unwrap_or(false),
            _ => false,
        };
    }
    any
}

/// Whether the mark was there.
fn clear_read_only(path: &Path) -> io::Result<bool> {
    let mut permissions = std::fs::metadata(path)?.permissions();
    if !cfg!(windows) || !permissions.readonly() {
        return Ok(false);
    }
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    std::fs::set_permissions(path, permissions)?;
    Ok(true)
}

/// What the drive under the folder `dir` has free for this process, or `None` when
/// Windows does not say. It refuses a plain path of 260 characters or more, which
/// the standard library opens without a word, so that one is asked for again under
/// its resolved name (`\\?\...`).
#[cfg(windows)]
pub fn free_bytes(dir: &Path) -> Option<u64> {
    free_bytes_at(dir).or_else(|| free_bytes_at(&std::fs::canonicalize(dir).ok()?))
}

#[cfg(windows)]
fn free_bytes_at(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0u64;
    // SAFETY: a NUL-terminated path and a valid output, both live for the call; the
    // other outputs are optional and passed as null.
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free)
}

/// Never known outside Windows.
#[cfg(not(windows))]
pub fn free_bytes(_dir: &Path) -> Option<u64> {
    None
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::path::PathBuf;
    use std::time::Duration;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("xiaohu-files-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn mark(path: &Path) {
        let mut permissions = std::fs::metadata(path).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(path, permissions).unwrap();
    }

    fn is_marked(path: &Path) -> bool {
        std::fs::metadata(path).unwrap().permissions().readonly()
    }

    #[test]
    fn a_file_held_for_a_moment_is_read_and_a_missing_one_is_told_at_once() {
        let dir = scratch("held");
        let file = dir.join("settings.ini");
        std::fs::write(&file, "x = 1").unwrap();
        let hold = || {
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&file)
                .unwrap()
        };

        let holder = hold();
        assert_eq!(
            read_held(&file, &[]).unwrap_err().raw_os_error(),
            Some(SHARING_VIOLATION)
        );
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            drop(holder);
        });
        let read = read_held(&file, START_WAITS_MS);
        release.join().unwrap();
        assert_eq!(read.unwrap(), b"x = 1");

        let long = &[60_000];
        let missing = read_held(&dir.join("none.ini"), long).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_copy_of_a_read_only_file_can_be_written() {
        let dir = scratch("copy");
        let (from, to) = (dir.join("from"), dir.join("to"));
        std::fs::write(&from, "save").unwrap();
        mark(&from);
        assert_eq!(copy_writable(&from, &to).unwrap(), 4);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&to)
            .unwrap()
            .sync_all()
            .unwrap();
        assert!(is_marked(&from), "the source stays as it is");
        remove_dir_all(&dir).unwrap();
    }

    /// The first try left its copy with the mark on it: the next one must get past it.
    #[test]
    fn a_copy_can_be_made_again_over_one_that_kept_its_mark() {
        let dir = scratch("copy-again");
        let (from, to) = (dir.join("from"), dir.join("to"));
        std::fs::write(&from, "save").unwrap();
        mark(&from);
        std::fs::copy(&from, &to).unwrap();
        assert!(is_marked(&to), "Windows copies the mark");
        assert_eq!(copy_writable(&from, &to).unwrap(), 4);
        assert!(!is_marked(&to));
        assert_eq!(std::fs::read(&to).unwrap(), b"save");
        remove_dir_all(&dir).unwrap();
    }

    /// With a drive that refuses to delete what is marked, as FAT32 and exFAT do.
    #[test]
    fn a_read_only_file_does_not_keep_its_folder() {
        fn any_marked(dir: &Path) -> bool {
            is_marked(dir)
                || std::fs::read_dir(dir).unwrap().flatten().any(|e| {
                    let path = e.path();
                    if path.is_dir() {
                        any_marked(&path)
                    } else {
                        is_marked(&path)
                    }
                })
        }
        let refuses = |dir: &Path| {
            if any_marked(dir) {
                Err(io::Error::from_raw_os_error(ACCESS_DENIED))
            } else {
                std::fs::remove_dir_all(dir)
            }
        };
        let dir = scratch("remove");
        let version = dir.join("v1");
        std::fs::create_dir(&version).unwrap();
        for name in ["0", "manifest"] {
            std::fs::write(version.join(name), name).unwrap();
            mark(&version.join(name));
        }
        assert!(refuses(&dir).is_err());
        remove_with(&dir, refuses).unwrap();
        assert!(!dir.exists());
    }

    #[test]
    fn what_a_link_leads_to_keeps_its_mark() {
        let dir = scratch("link");
        let (own, elsewhere) = (dir.join("own"), dir.join("elsewhere"));
        std::fs::create_dir(&own).unwrap();
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("file"), "x").unwrap();
        mark(&elsewhere.join("file"));
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([own.join("link"), elsewhere.clone()])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        assert!(!clear_below(&own));
        assert!(!clear_below(&own.join("link")));
        assert!(is_marked(&elsewhere.join("file")));
        std::fs::remove_dir(own.join("link")).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_free_space_of_a_folder_with_a_long_path_is_known() {
        let dir = scratch("long");
        let mut deep = dir.clone();
        while deep.as_os_str().len() < 280 {
            deep.push("d".repeat(40));
        }
        std::fs::create_dir_all(&deep).unwrap();
        assert!(free_bytes(&dir).is_some_and(|free| free > 0));
        assert!(free_bytes(&deep).is_some_and(|free| free > 0));
        assert_eq!(free_bytes(&dir.join("missing")), None);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
