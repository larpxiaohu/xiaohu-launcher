//! Virtual drives over host folders: on the console, title storage is a
//! drive of its own, and titles build paths on that assumption.
//!
//! Every title import that takes a path is bound here. A path on a virtual
//! drive (`X:\..`, `X:/..`, `X:`, `\\?\X:\..`) is rewritten to the host
//! folder behind it and handed to the host's own function; any other path
//! goes to the host unchanged. A rewritten narrow path goes to the host's
//! wide twin, so host folders outside the ANSI code page work; never to our
//! wide wrapper, which would rewrite the host path a second time when its
//! drive letter is mounted too. Letters are chosen among those the host
//! does not use, so no host drive is hidden.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]
#![allow(clippy::too_many_arguments)]

use std::ffi::{CStr, c_char, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use windows_sys::Win32::Globalization::{CP_ACP, MultiByteToWideChar};
use windows_sys::Win32::Storage::FileSystem::GetLogicalDrives;

use crate::{HleModule, hle_export};

/// The host's own function: what the import would have been bound to.
macro_rules! host {
    ($dll:literal, $name:literal: $ty:ty) => {{
        static ADDRESS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        let address = *ADDRESS.get_or_init(|| {
            crate::host::function($dll, $name)
                .unwrap_or_else(|| panic!("the host lacks {}!{}", $dll, $name))
        });
        // SAFETY: the host exports this function with this signature.
        unsafe { std::mem::transmute::<usize, $ty>(address) }
    }};
}
pub(crate) use host;

/// Mounted drives indexed by `letter - b'A'` (`0..26`): host root (UTF-16,
/// no trailing separator except for a bare drive root, no NUL).
static DRIVES: RwLock<[Option<Vec<u16>>; 26]> = RwLock::new([const { None }; 26]);
/// Bitmask of mounted drive letters (`1 << (letter - b'A')`), checked without
/// locking so non-virtual host paths (`C:\...`) take zero locks and zero
/// ANSI-to-UTF-16 conversions.
static MOUNTED_MASK: AtomicU32 = AtomicU32::new(0);

fn drives_read() -> RwLockReadGuard<'static, [Option<Vec<u16>>; 26]> {
    DRIVES.read().unwrap_or_else(|e| e.into_inner())
}

fn drives_write() -> RwLockWriteGuard<'static, [Option<Vec<u16>>; 26]> {
    DRIVES.write().unwrap_or_else(|e| e.into_inner())
}

#[inline]
fn drive_index(letter: u8) -> Option<usize> {
    letter
        .is_ascii_alphabetic()
        .then(|| usize::from(letter.to_ascii_uppercase() - b'A'))
}

#[inline]
fn is_mounted(index: usize) -> bool {
    MOUNTED_MASK.load(Ordering::Acquire) & (1u32 << index) != 0
}

/// Gives the host folder `root` a drive letter (the same one if it already
/// has one): the highest letter neither the host nor another mount uses.
pub fn mount(root: &Path) -> Option<char> {
    let wide = root_wide(root);
    let mut drives = drives_write();
    if let Some(idx) = drives.iter().position(|r| r.as_ref() == Some(&wide)) {
        return Some((b'A' + idx as u8) as char);
    }
    // SAFETY: no arguments.
    let host = unsafe { GetLogicalDrives() };
    let letter = (b'D'..=b'Z').rev().find(|&l| {
        let idx = usize::from(l - b'A');
        host >> idx & 1 == 0 && drives[idx].is_none()
    })?;
    let idx = usize::from(letter - b'A');
    tracing::debug!(drive = %char::from(letter), root = %root.display(), "virtual drive: mounted");
    drives[idx] = Some(wide);
    MOUNTED_MASK.fetch_or(1u32 << idx, Ordering::Release);
    Some(letter.into())
}

static FILE_READ_FAST: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// Resolves `XIAOHU_FILE_READ_FAST` once at startup (default ON since 3.2.3;
/// `XIAOHU_FILE_READ_FAST=0` restores the 3.2.2 reads) and logs its
/// state once. When ON:
/// - `dstorage` coalesces nearby file reads within a submitted batch, caches
///   immutable read-only archive lengths, and enables OS read-ahead on archives;
/// - `files` enables host caching on read-only non-overlapped opens (unless
///   explicitly disabled via `XIAOHU_FILE_BUFFERED=0`) and bounces synchronous
///   `ReadFile` through a 4 KiB-aligned buffer so disk I/O never holds
///   `title_memory_reading` or trips GPU write-guard retries.
pub(crate) fn init_file_read_fast() -> bool {
    *FILE_READ_FAST.get_or_init(|| {
        let on = match std::env::var_os("XIAOHU_FILE_READ_FAST") {
            None => true,
            Some(_) => xiaohu_core::switch::on("XIAOHU_FILE_READ_FAST"),
        };
        tracing::info!(
            on,
            "perf: coalesce DirectStorage reads, cache archive sizes, enable read-ahead, and bounce synchronous ReadFile (XIAOHU_FILE_READ_FAST)"
        );
        on
    })
}

#[inline]
pub(crate) fn file_read_fast() -> bool {
    init_file_read_fast()
}

/// Gives the host folder `root` a drive letter the console fixes (titles
/// open their package as `G:\..` and temporary files as `T:\..`). A host
/// drive of that letter is hidden from the title.
pub fn mount_at(letter: char, root: &Path) {
    let _ = init_file_read_fast();
    let letter = letter.to_ascii_uppercase();
    let Some(index) = u32::from(letter)
        .checked_sub(u32::from('A'))
        .filter(|i| *i < 26)
    else {
        return;
    };
    // SAFETY: no arguments.
    let hides_host_drive = unsafe { GetLogicalDrives() } >> index & 1 != 0;
    tracing::debug!(drive = %letter, root = %root.display(), hides_host_drive, "virtual drive: mounted");
    let mut drives = drives_write();
    drives[index as usize] = Some(root_wide(root));
    MOUNTED_MASK.fetch_or(1u32 << index, Ordering::Release);
}

/// `root` as UTF-16, absolute, without trailing separators (a drive root,
/// including a verbatim drive root like `\\?\D:\`, keeps its own).
fn root_wide(root: &Path) -> Vec<u16> {
    let root = std::path::absolute(root).unwrap_or_else(|_| root.to_owned());
    let mut wide: Vec<u16> = root.as_os_str().encode_wide().collect();
    let min_len = if wide.starts_with(&VERBATIM) { 7 } else { 3 };
    while wide.len() > min_len && wide.last().is_some_and(|c| SEPARATORS.contains(c)) {
        wide.pop();
    }
    wide
}

const SEPARATORS: [u16; 2] = [b'\\' as u16, b'/' as u16];
const VERBATIM: [u16; 4] = [b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];

/// Bound NUL scans on caller-supplied path pointers to the Windows extended
/// path ceiling (32,767 units + NUL) so an unterminated buffer cannot walk
/// indefinitely across memory.
const PATH_CAP: usize = 32_768;

/// Host paths from this length on take the `\\?\` form, which lifts the
/// host's MAX_PATH limit (248 characters for a directory, 260 for a file).
const LONG: usize = 248;

/// `root` and the title's `tail` as a `\\?\` path. That form turns off the
/// host's own clean-up, so `/` becomes `\` and `.` and `..` are resolved
/// here (`..` stops at the root).
fn verbatim(root: &[u16], tail: &[u16]) -> Vec<u16> {
    let backslash = u16::from(b'\\');
    let mut out = if root.starts_with(&VERBATIM) {
        root.to_vec()
    } else if let Some(unc) = root.strip_prefix(&[backslash; 2][..]) {
        let mut out = VERBATIM.to_vec();
        out.extend("UNC\\".encode_utf16());
        out.extend_from_slice(unc);
        out
    } else {
        [&VERBATIM[..], root].concat()
    };
    while out.last() == Some(&backslash) {
        out.pop();
    }
    out.extend(clean_tail(tail));
    out
}

/// The title's `tail` (what follows `X:` on a virtual drive) as
/// `\part\part`, `/` turned to `\`, with `.` and `..` resolved here and `..`
/// stopping at the root: left to the host, `X:\..\..` would climb out of the
/// folder the drive stands for. A trailing separator stays (a directory
/// asked for as one); nothing left is the root, `\`.
fn clean_tail(tail: &[u16]) -> Vec<u16> {
    let backslash = u16::from(b'\\');
    let dot = u16::from(b'.');
    let mut parts: Vec<&[u16]> = Vec::new();
    for part in tail.split(|c| SEPARATORS.contains(c)) {
        match part {
            [] => {}
            [d] if *d == dot => {}
            [d, e] if [*d, *e] == [dot; 2] => drop(parts.pop()),
            _ => parts.push(part),
        }
    }
    let mut out = Vec::with_capacity(tail.len() + 1);
    for part in &parts {
        out.push(backslash);
        out.extend_from_slice(part);
    }
    if out.is_empty() || (tail.last().is_some_and(|c| SEPARATORS.contains(c))) {
        out.push(backslash);
    }
    out
}

/// Rewrites the title's `tail` against the host `root`, returning a
/// NUL-terminated UTF-16 host path. The tail is cleaned either way
/// ([`clean_tail`], [`verbatim`]): `X:\..\..` stays inside the folder the
/// drive stands for.
fn rewrite_with_root(root: &[u16], is_verbatim: bool, tail: &[u16]) -> Vec<u16> {
    let mut base = root;
    while let [rest @ .., last] = base
        && SEPARATORS.contains(last)
    {
        base = rest;
    }
    let clean = clean_tail(tail);
    if is_verbatim || base.len() + clean.len() >= LONG {
        let mut out = verbatim(root, tail);
        out.push(0);
        return out;
    }
    let mut out = Vec::with_capacity(base.len() + clean.len() + 1);
    out.extend_from_slice(base);
    // `X:` and `X:name` are relative to the root, as `X:\name` is.
    out.extend(clean);
    out.push(0);
    out
}

/// The host path, NUL-terminated, for `path` (without its NUL) if it is on
/// a virtual drive.
pub(crate) fn translate(path: &[u16]) -> Option<Vec<u16>> {
    let (is_verbatim, rest) = match path.strip_prefix(&VERBATIM[..]) {
        Some(rest) => (true, rest),
        None => (false, path),
    };
    let &[letter, colon, ..] = rest else {
        return None;
    };
    if colon != u16::from(b':') {
        return None;
    }
    let index = u8::try_from(letter).ok().and_then(drive_index)?;
    if !is_mounted(index) {
        return None;
    }
    let drives = drives_read();
    let root = drives[index].as_deref()?;
    let tail = &rest[2..];
    Some(rewrite_with_root(root, is_verbatim, tail))
}

/// A title's wide path: the host path when it is on a virtual drive, else
/// the title's own pointer.
struct Wide(*const u16, Option<Vec<u16>>);

impl Wide {
    fn ptr(&self) -> *const u16 {
        self.1.as_ref().map_or(self.0, |p| p.as_ptr())
    }
}

fn wide(path: *const u16) -> Wide {
    if path.is_null() {
        return Wide(path, None);
    }
    // SAFETY: the title passes a NUL-terminated path; stop scanning after
    // `PATH_CAP` units so an unterminated pointer cannot walk unboundedly.
    let len = (0..PATH_CAP).take_while(|&i| unsafe { *path.add(i) != 0 }).count();
    if len == PATH_CAP {
        return Wide(path, None);
    }
    // SAFETY: `len < PATH_CAP` units before the NUL.
    let path_slice = unsafe { std::slice::from_raw_parts(path, len) };
    let host = translate(path_slice);
    trace(path_slice, host.as_deref());
    Wide(path, host)
}

/// Every title path at trace level, with the host path if rewritten.
fn trace(path: &[u16], host: Option<&[u16]>) {
    tracing::trace!(
        path = %String::from_utf16_lossy(path),
        host = host.map(|h| String::from_utf16_lossy(&h[..h.len() - 1])),
        "title path: passed to the host"
    );
}

/// A narrow path (ANSI code page, as the host decodes it) on a virtual
/// drive, as a wide host path.
fn narrow(path: *const c_char) -> Option<Vec<u16>> {
    if path.is_null() {
        return None;
    }
    // SAFETY: the title passes a NUL-terminated path; bound scan to `PATH_CAP`.
    let len = (0..PATH_CAP).take_while(|&i| unsafe { *path.add(i) != 0 }).count();
    if len == PATH_CAP {
        return None;
    }
    // SAFETY: `len < PATH_CAP` bytes before the NUL.
    let bytes = unsafe { std::slice::from_raw_parts(path.cast::<u8>(), len) };
    // The drive part is ASCII in every code page; skip Win32 conversion and
    // allocation unless the drive letter is actually mounted.
    match bytes.strip_prefix(br"\\?\").unwrap_or(bytes) {
        [letter, b':', ..] if drive_index(*letter).is_some_and(is_mounted) => {}
        _ => {
            tracing::trace!(path = %String::from_utf8_lossy(bytes), "title path: passed to the host");
            return None;
        }
    }
    let len = i32::try_from(bytes.len()).ok()?;
    // SAFETY: sizing call, then a call with room for `n` units.
    let wide = unsafe {
        let n = MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), len, std::ptr::null_mut(), 0);
        let mut wide = vec![0u16; usize::try_from(n).ok()?];
        MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), len, wide.as_mut_ptr(), n);
        wide
    };
    let host = translate(&wide);
    trace(&wide, host.as_deref());
    host
}

/// An ASCII mode string (`"rb"`, `"w, ccs=UTF-8"`) for a wide CRT call.
fn widen(mode: *const c_char) -> Vec<u16> {
    if mode.is_null() {
        return vec![0];
    }
    // SAFETY: a NUL-terminated mode string.
    let bytes = unsafe { CStr::from_ptr(mode) }.to_bytes();
    bytes.iter().map(|&b| u16::from(b)).chain([0]).collect()
}

type Handle = *mut c_void;
type File = *mut c_void;

// kernel32 and its file API sets.

/// `VICTORY_FILE_BUFFERED=1` / `XIAOHU_FILE_BUFFERED=1` (opt-in): strips
/// `FILE_FLAG_NO_BUFFERING` and `FILE_FLAG_RANDOM_ACCESS` on non-overlapped
/// read-only archive opens so the Windows file cache and read-ahead serve small
/// synchronous reads. Writable and overlapped (scatter-read) opens keep their
/// exact flags.
mod title_io {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    const NO_BUFFERING: u32 = 0x2000_0000;
    const RANDOM_ACCESS: u32 = 0x1000_0000;
    const OVERLAPPED: u32 = 0x4000_0000;
    /// GENERIC_WRITE, GENERIC_ALL, FILE_WRITE_DATA, FILE_APPEND_DATA.
    const WRITES: u32 = 0x4000_0000 | 0x1000_0000 | 0x0000_0002 | 0x0000_0004;

    pub(super) fn resolve_buffered(
        explicit_victory: Option<&str>,
        explicit_xiaohu: Option<&str>,
        file_read_fast: bool,
    ) -> bool {
        let explicit = explicit_xiaohu
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| explicit_victory.map(str::trim).filter(|s| !s.is_empty()));
        if !file_read_fast {
            return explicit == Some("1");
        }
        match explicit {
            Some(v)
                if v.eq_ignore_ascii_case("0")
                    || v.eq_ignore_ascii_case("off")
                    || v.eq_ignore_ascii_case("false")
                    || v.eq_ignore_ascii_case("no") =>
            {
                false
            }
            _ => true,
        }
    }

    pub(super) fn buffered() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            let v = std::env::var("VICTORY_FILE_BUFFERED").ok();
            let x = std::env::var("XIAOHU_FILE_BUFFERED").ok();
            let fast = super::file_read_fast();
            let on = resolve_buffered(v.as_deref(), x.as_deref(), fast);
            if on {
                let via = if fast && v.is_none() && x.is_none() {
                    "XIAOHU_FILE_READ_FAST=1"
                } else {
                    "VICTORY_FILE_BUFFERED=1"
                };
                tracing::info!(
                    "title files: read-only non-overlapped opens use host file cache ({via})"
                );
            }
            on
        })
    }

    #[inline]
    pub(super) fn sent(access: u32, flags: u32, on: bool) -> u32 {
        if on && (access & WRITES) == 0 && (flags & OVERLAPPED) == 0 {
            flags & !(NO_BUFFERING | RANDOM_ACCESS)
        } else {
            flags
        }
    }

    pub(super) fn flags(access: u32, flags: u32) -> u32 {
        let on = buffered();
        let out = sent(access, flags, on);
        if out != flags {
            static BUFFERED_OPENS: AtomicU64 = AtomicU64::new(0);
            let opens = BUFFERED_OPENS.fetch_add(1, Relaxed) + 1;
            if opens.is_power_of_two() {
                tracing::debug!(opens, flags, sent = out, "title file buffered opens");
            }
        }
        out
    }
}

pub extern "system" fn CreateFileW(
    path: *const u16,
    access: u32,
    share: u32,
    security: *const c_void,
    disposition: u32,
    flags: u32,
    template: Handle,
) -> Handle {
    let p = wide(path);
    let flags = title_io::flags(access, flags);
    let file = host!("kernel32.dll", "CreateFileW": extern "system" fn(*const u16, u32, u32, *const c_void, u32, u32, Handle) -> Handle)(
        p.ptr(),
        access,
        share,
        security,
        disposition,
        flags,
        template,
    );
    crate::phone_photos::opened(p.1.as_deref(), access, file as usize);
    file
}

pub extern "system" fn CreateFileA(
    path: *const c_char,
    access: u32,
    share: u32,
    security: *const c_void,
    disposition: u32,
    flags: u32,
    template: Handle,
) -> Handle {
    let flags = title_io::flags(access, flags);
    let p = narrow(path);
    let file = match &p {
        Some(p) => {
            host!("kernel32.dll", "CreateFileW": extern "system" fn(*const u16, u32, u32, *const c_void, u32, u32, Handle) -> Handle)(
                p.as_ptr(),
                access,
                share,
                security,
                disposition,
                flags,
                template,
            )
        }
        None => {
            host!("kernel32.dll", "CreateFileA": extern "system" fn(*const c_char, u32, u32, *const c_void, u32, u32, Handle) -> Handle)(
                path,
                access,
                share,
                security,
                disposition,
                flags,
                template,
            )
        }
    };
    crate::phone_photos::opened(p.as_deref(), access, file as usize);
    file
}

/// Used by Bink.
pub extern "system" fn CreateFile2(
    path: *const u16,
    access: u32,
    share: u32,
    disposition: u32,
    params: *const c_void,
) -> Handle {
    use windows_sys::Win32::Storage::FileSystem::CREATEFILE2_EXTENDED_PARAMETERS;
    let p = wide(path);
    let mut copy: CREATEFILE2_EXTENDED_PARAMETERS;
    let mut params = params;
    if title_io::buffered() && !params.is_null() {
        // SAFETY: `params` begins with `dwSize: u32`.
        let size = unsafe { params.cast::<u32>().read_unaligned() } as usize;
        if size == std::mem::size_of::<CREATEFILE2_EXTENDED_PARAMETERS>() {
            // SAFETY: size matches `CREATEFILE2_EXTENDED_PARAMETERS`.
            copy = unsafe { params.cast::<CREATEFILE2_EXTENDED_PARAMETERS>().read_unaligned() };
            let updated = title_io::flags(access, copy.dwFileFlags);
            if updated != copy.dwFileFlags {
                copy.dwFileFlags = updated;
                params = std::ptr::from_ref(&copy).cast();
            }
        }
    }
    let file = host!("kernel32.dll", "CreateFile2": extern "system" fn(*const u16, u32, u32, u32, *const c_void) -> Handle)(
        p.ptr(),
        access,
        share,
        disposition,
        params,
    );
    crate::phone_photos::opened(p.1.as_deref(), access, file as usize);
    file
}

/// The host's own. What the title writes into a photo of the in-game camera is looked at once it is written
/// (`crate::phone_photos`); for every other file that is one comparison.
pub extern "system" fn WriteFile(
    file: Handle,
    buffer: *const u8,
    len: u32,
    done: *mut u32,
    overlapped: *mut c_void,
) -> i32 {
    let ok = host!("kernel32.dll", "WriteFile": extern "system" fn(Handle, *const u8, u32, *mut u32, *mut c_void) -> i32)(
        file, buffer, len, done, overlapped,
    );
    if crate::phone_photos::watches(file as usize) {
        photo_written(file, buffer, len, done, overlapped, ok);
    }
    ok
}

#[cold]
fn photo_written(file: Handle, buffer: *const u8, len: u32, done: *mut u32, overlapped: *mut c_void, ok: i32) {
    use windows_sys::Win32::System::IO::OVERLAPPED;
    let bytes = (ok != 0 && !buffer.is_null()).then(|| {
        // SAFETY: the host has just written the count there.
        let count = if done.is_null() { len } else { unsafe { done.read_unaligned() }.min(len) };
        // SAFETY: the host has just read these bytes of the title's.
        unsafe { std::slice::from_raw_parts(buffer, count as usize) }
    });
    let place = (!overlapped.is_null()).then(|| {
        // SAFETY: the title's own, which names the place in the file.
        let at = unsafe { (*overlapped.cast::<OVERLAPPED>()).Anonymous.Anonymous };
        u64::from(at.OffsetHigh) << 32 | u64::from(at.Offset)
    });
    crate::phone_photos::wrote(file as usize, bytes, place);
}

pub extern "system" fn DeleteFileA(path: *const c_char) -> i32 {
    match narrow(path) {
        Some(p) => {
            host!("kernel32.dll", "DeleteFileW": extern "system" fn(*const u16) -> i32)(p.as_ptr())
        }
        None => {
            host!("kernel32.dll", "DeleteFileA": extern "system" fn(*const c_char) -> i32)(path)
        }
    }
}

pub extern "system" fn DeleteFileW(path: *const u16) -> i32 {
    let p = wide(path);
    host!("kernel32.dll", "DeleteFileW": extern "system" fn(*const u16) -> i32)(p.ptr())
}

pub extern "system" fn RemoveDirectoryW(path: *const u16) -> i32 {
    let p = wide(path);
    host!("kernel32.dll", "RemoveDirectoryW": extern "system" fn(*const u16) -> i32)(p.ptr())
}

pub extern "system" fn SetFileAttributesW(path: *const u16, attributes: u32) -> i32 {
    let p = wide(path);
    host!("kernel32.dll", "SetFileAttributesW": extern "system" fn(*const u16, u32) -> i32)(
        p.ptr(),
        attributes,
    )
}

pub extern "system" fn GetFileAttributesA(path: *const c_char) -> u32 {
    match narrow(path) {
        Some(p) => {
            host!("kernel32.dll", "GetFileAttributesW": extern "system" fn(*const u16) -> u32)(
                p.as_ptr(),
            )
        }
        None => {
            host!("kernel32.dll", "GetFileAttributesA": extern "system" fn(*const c_char) -> u32)(
                path,
            )
        }
    }
}

pub extern "system" fn CreateDirectoryW(path: *const u16, security: *const c_void) -> i32 {
    let p = wide(path);
    host!("kernel32.dll", "CreateDirectoryW": extern "system" fn(*const u16, *const c_void) -> i32)(
        p.ptr(),
        security,
    )
}

pub extern "system" fn GetFileAttributesExW(
    path: *const u16,
    level: i32,
    info: *mut c_void,
) -> i32 {
    let p = wide(path);
    host!("kernel32.dll", "GetFileAttributesExW": extern "system" fn(*const u16, i32, *mut c_void) -> i32)(
        p.ptr(),
        level,
        info,
    )
}

pub extern "system" fn GetFileAttributesW(path: *const u16) -> u32 {
    let p = wide(path);
    host!("kernel32.dll", "GetFileAttributesW": extern "system" fn(*const u16) -> u32)(p.ptr())
}

pub extern "system" fn GetDiskFreeSpaceExW(
    path: *const u16,
    available: *mut u64,
    total: *mut u64,
    free: *mut u64,
) -> i32 {
    let p = wide(path);
    host!("kernel32.dll", "GetDiskFreeSpaceExW": extern "system" fn(*const u16, *mut u64, *mut u64, *mut u64) -> i32)(
        p.ptr(),
        available,
        total,
        free,
    )
}

/// Wants a volume root: a virtual drive answers for the host volume its
/// folder is on.
pub extern "system" fn GetDiskFreeSpaceW(
    root: *const u16,
    sectors_per_cluster: *mut u32,
    bytes_per_sector: *mut u32,
    free_clusters: *mut u32,
    clusters: *mut u32,
) -> i32 {
    let mut p = wide(root);
    if let Some(host) = &mut p.1 {
        let slice = host.strip_prefix(&VERBATIM[..]).unwrap_or(&host[..]);
        if let [letter, colon, sep, ..] = *slice
            && colon == u16::from(b':')
            && SEPARATORS.contains(&sep)
        {
            *host = vec![letter, colon, sep, 0];
        }
    }
    host!("kernel32.dll", "GetDiskFreeSpaceW": extern "system" fn(*const u16, *mut u32, *mut u32, *mut u32, *mut u32) -> i32)(
        p.ptr(),
        sectors_per_cluster,
        bytes_per_sector,
        free_clusters,
        clusters,
    )
}

pub extern "system" fn FindFirstFileW(path: *const u16, data: *mut c_void) -> Handle {
    let p = wide(path);
    host!("kernel32.dll", "FindFirstFileW": extern "system" fn(*const u16, *mut c_void) -> Handle)(
        p.ptr(),
        data,
    )
}

pub extern "system" fn FindFirstFileExW(
    path: *const u16,
    level: i32,
    data: *mut c_void,
    search: i32,
    filter: *mut c_void,
    flags: u32,
) -> Handle {
    let p = wide(path);
    host!("kernel32.dll", "FindFirstFileExW": extern "system" fn(*const u16, i32, *mut c_void, i32, *mut c_void, u32) -> Handle)(
        p.ptr(),
        level,
        data,
        search,
        filter,
        flags,
    )
}

pub extern "system" fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32 {
    let (from, to) = (wide(from), wide(to));
    host!("kernel32.dll", "MoveFileExW": extern "system" fn(*const u16, *const u16, u32) -> i32)(
        from.ptr(),
        to.ptr(),
        flags,
    )
}

pub extern "system" fn SetCurrentDirectoryA(path: *const c_char) -> i32 {
    match narrow(path) {
        Some(p) => {
            host!("kernel32.dll", "SetCurrentDirectoryW": extern "system" fn(*const u16) -> i32)(
                p.as_ptr(),
            )
        }
        None => {
            host!("kernel32.dll", "SetCurrentDirectoryA": extern "system" fn(*const c_char) -> i32)(
                path,
            )
        }
    }
}

// The C runtime (ucrtbase, which the title's CRT imports bind to).

pub extern "C" fn _wfopen(path: *const u16, mode: *const u16) -> File {
    let p = wide(path);
    host!("ucrtbase.dll", "_wfopen": extern "C" fn(*const u16, *const u16) -> File)(p.ptr(), mode)
}

pub extern "C" fn _wfopen_s(out: *mut File, path: *const u16, mode: *const u16) -> i32 {
    let p = wide(path);
    host!("ucrtbase.dll", "_wfopen_s": extern "C" fn(*mut File, *const u16, *const u16) -> i32)(
        out,
        p.ptr(),
        mode,
    )
}

pub extern "C" fn _wfsopen(path: *const u16, mode: *const u16, share: i32) -> File {
    let p = wide(path);
    host!("ucrtbase.dll", "_wfsopen": extern "C" fn(*const u16, *const u16, i32) -> File)(
        p.ptr(),
        mode,
        share,
    )
}

// Kernel reads into title memory. The GPU side leaves blocks of title GPU
// buffers read-only to see the title's next write, and the kernel's writes
// fail there instead of faulting into its handler; the title's
// synchronous reads (title+0x313fc0) read straight into 4 KiB-aligned
// destinations and retry a failed `ReadFile` forever. So the destination
// is opened first, and stays open until the read is over
// (`XIAOHU_WRITE_PIN`). Switched off, a block guarded again before the kernel
// writes it (a refresh on another thread) fails that `ReadFile`, and the
// title's retry opens it again; `fread` has no such retry and reads beside
// instead (see there).

const READFILE_BOUNCE_MAX: usize = 4 << 20;
const READFILE_BOUNCE_RETAIN: usize = 1 << 20;
const READFILE_BOUNCE_ALIGN: usize = 4096;

/// A reusable 4 KiB-aligned scratch buffer for bouncing synchronous `ReadFile`
/// calls so disk I/O neither holds `title_memory_reading` (which can stall
/// `XMemMapPhysicalPages`) nor fails/retries on GPU write-guard re-arming,
/// while preserving 4 KiB alignment for handles that still carry
/// `FILE_FLAG_NO_BUFFERING`.
struct AlignedBounce {
    ptr: std::ptr::NonNull<u8>,
    cap: usize,
}

impl AlignedBounce {
    const fn empty() -> Self {
        Self {
            ptr: std::ptr::NonNull::dangling(),
            cap: 0,
        }
    }

    fn ensure(&mut self, min_len: usize) -> Option<*mut u8> {
        let needed = min_len.checked_next_multiple_of(READFILE_BOUNCE_ALIGN)?;
        if needed == 0 {
            return None;
        }
        if self.cap >= needed {
            return Some(self.ptr.as_ptr());
        }
        let layout = std::alloc::Layout::from_size_align(needed, READFILE_BOUNCE_ALIGN).ok()?;
        // SAFETY: `needed > 0` and alignment is a power of two (4096).
        let raw = unsafe { std::alloc::alloc(layout) };
        let ptr = std::ptr::NonNull::new(raw)?;
        self.clear();
        self.ptr = ptr;
        self.cap = needed;
        Some(self.ptr.as_ptr())
    }

    fn trim(&mut self) {
        if self.cap > READFILE_BOUNCE_RETAIN {
            self.clear();
        }
    }

    fn clear(&mut self) {
        if self.cap > 0 {
            if let Ok(layout) = std::alloc::Layout::from_size_align(self.cap, READFILE_BOUNCE_ALIGN) {
                // SAFETY: `self.ptr` was allocated with this exact `layout`.
                unsafe { std::alloc::dealloc(self.ptr.as_ptr(), layout) };
            }
            self.ptr = std::ptr::NonNull::dangling();
            self.cap = 0;
        }
    }
}

impl Drop for AlignedBounce {
    fn drop(&mut self) {
        self.clear();
    }
}

type HostReadFileFn =
    extern "system" fn(*mut c_void, *mut u8, u32, *mut u32, *mut c_void) -> i32;

static READ_BOUNCE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// `XIAOHU_READ_BOUNCE=1` (the launcher sets it below Windows 11): every
/// synchronous `ReadFile` goes through our buffer, whatever its size. On a
/// Windows 10 PC the one 271 MiB read of the shader database into mapped title
/// memory reported every byte and left runs of zeros, and the title stopped
/// about 2 s into the start; read in pieces through a buffer it was whole.
fn read_bounce() -> bool {
    *READ_BOUNCE.get_or_init(|| {
        let on = xiaohu_core::switch::on("XIAOHU_READ_BOUNCE");
        if on {
            tracing::info!("large reads: in pieces through our buffer (XIAOHU_READ_BOUNCE=1)");
        }
        on
    })
}

/// Whether a synchronous read of `len` bytes goes through our buffer.
fn bounces(len: usize, fast: bool, all: bool) -> bool {
    len > 0 && (all || (fast && len <= READFILE_BOUNCE_MAX))
}

/// Said once: that `XIAOHU_READ_BOUNCE` had a large read to act on.
fn note_large_bounce(len: u32) {
    static SAID: std::sync::Once = std::sync::Once::new();
    if len as usize > READFILE_BOUNCE_MAX {
        SAID.call_once(|| {
            tracing::info!(len, "large reads: a read went in pieces through our buffer");
        });
    }
}

/// Reads through `bounce`, [`READFILE_BOUNCE_MAX`] bytes at a time, up to
/// `len` or the first short piece. A piece that fails fails the whole read,
/// with the file's position where it was: the title asks again for all of it.
fn read_file_bounced_with(
    file: *mut c_void,
    buffer: *mut u8,
    len: u32,
    read: *mut u32,
    bounce: &mut AlignedBounce,
    host_read: HostReadFileFn,
) -> Option<i32> {
    use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
    use windows_sys::Win32::Storage::FileSystem::{FILE_CURRENT, SetFilePointerEx};
    let scratch = bounce.ensure((len as usize).min(READFILE_BOUNCE_MAX))?;
    let mut total: u32 = 0;
    let (done, error) = loop {
        let want = (len - total).min(READFILE_BOUNCE_MAX as u32);
        let mut got: u32 = 0;
        let (mut done, error) = {
            let _hitch = xiaohu_gpu::hitch_file_read_of(xiaohu_gpu::FileReadSource::ReadFile);
            let done = host_read(file, scratch, want, &mut got, std::ptr::null_mut());
            // SAFETY: plain call.
            (done, unsafe { GetLastError() })
        };
        if done == 0 && total > 0 {
            // SAFETY: plain call on the caller's handle; no new position asked for.
            let back = unsafe {
                SetFilePointerEx(file, -i64::from(total), std::ptr::null_mut(), FILE_CURRENT)
            };
            if back != 0 {
                total = 0;
            } else {
                // No way back: what is in counts, as a short read.
                done = 1;
            }
            break (done, error);
        }
        let copied = got.min(want);
        if copied > 0 {
            // SAFETY: `total + copied <= len`, and `buffer` holds `len` bytes.
            let to = unsafe { buffer.add(total as usize) };
            let written = xiaohu_gpu::kernel_write_begins(to as usize, copied as usize);
            // SAFETY: `scratch` holds at least `want` bytes, `to` the rest of `len`.
            unsafe { std::ptr::copy_nonoverlapping(scratch, to, copied as usize) };
            xiaohu_gpu::kernel_wrote(written);
        }
        total += copied;
        if done == 0 || copied < want || total == len {
            break (done, error);
        }
    };
    // SAFETY: caller passed a non-null `read` pointer for synchronous `ReadFile`.
    unsafe { *read = total };
    bounce.trim();
    // SAFETY: plain call.
    unsafe { SetLastError(error) };
    Some(done)
}

fn try_read_file_bounced(
    file: *mut c_void,
    buffer: *mut u8,
    len: u32,
    read: *mut u32,
    host_read: HostReadFileFn,
) -> Option<i32> {
    thread_local! {
        static BOUNCE: std::cell::RefCell<AlignedBounce> =
            const { std::cell::RefCell::new(AlignedBounce::empty()) };
    }
    BOUNCE
        .try_with(|cell| match cell.try_borrow_mut() {
            Ok(mut bounce) => read_file_bounced_with(file, buffer, len, read, &mut bounce, host_read),
            Err(_) => {
                let mut temp = AlignedBounce::empty();
                read_file_bounced_with(file, buffer, len, read, &mut temp, host_read)
            }
        })
        .unwrap_or_else(|_| {
            let mut temp = AlignedBounce::empty();
            read_file_bounced_with(file, buffer, len, read, &mut temp, host_read)
        })
}

// Reads that fail. The title asks for a refused read again without end: the
// read at a position (title+0x314200) gives up at the errors 6, 38 and 87 only
// and else asks again after a `Sleep(1)`, the plain one (title+0x3142e0) at
// once and at any error. A bad sector or a drive that dropped off is then a
// loading picture that never ends, or a processor held for ever.

/// From this many refusals of the same read on, each waits a little before the
/// title hears of it, and a page that is only guarded again is worth a line.
const REFUSED_FOR_LONG: u32 = 64;
const REFUSED_NAP: std::time::Duration = std::time::Duration::from_millis(10);
/// Lines about refused reads in one run of the game, at most.
const REFUSED_LINES: u32 = 100;

/// The last read of a thread, if it was refused: what was asked for (file,
/// buffer, bytes), and how often in a row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RefusedRead {
    asked: (usize, usize, u32),
    times: u32,
}

impl RefusedRead {
    const NONE: Self = Self { asked: (0, 0, 0), times: 0 };

    /// This one after a read of `asked` that ended with `error`.
    fn after(self, asked: (usize, usize, u32), error: u32) -> Self {
        use windows_sys::Win32::Foundation::{ERROR_HANDLE_EOF, ERROR_IO_PENDING};
        // The end of the file, and a read still under way: nothing was refused.
        if matches!(error, ERROR_HANDLE_EOF | ERROR_IO_PENDING) {
            return Self::NONE;
        }
        let before = if self.asked == asked { self.times } else { 0 };
        Self { asked, times: before.saturating_add(1) }
    }

    /// Whether this refusal is worth a line. The first ones at a page guarded
    /// again are ours, and the title's next try cures them.
    fn worth_a_line(self, error: u32) -> bool {
        self.times.is_power_of_two()
            && (error != windows_sys::Win32::Foundation::ERROR_NOACCESS
                || self.times >= REFUSED_FOR_LONG)
    }

    fn worth_a_nap(self) -> bool {
        self.times >= REFUSED_FOR_LONG
    }
}

/// Whether a read refused again and again waits a little each time
/// (`XIAOHU_READ_REFUSED_NAP` / `VICTORY_READ_REFUSED_NAP`, on unless an off
/// word is given).
fn read_refused_nap() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_READ_REFUSED_NAP", "VICTORY_READ_REFUSED_NAP")
            .unwrap_or(true)
    })
}

/// The name of an open file, without its folders.
fn file_name_of(file: *mut c_void) -> Option<String> {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_TYPE_DISK, FileNameInfo, GetFileInformationByHandleEx, GetFileType,
    };
    // `FILE_NAME_INFO`: the bytes of the name, then the name in UTF-16.
    let mut info = [0u32; 1 + 512];
    // SAFETY: plain calls on the caller's handle, with a buffer of that size.
    let named = unsafe {
        GetFileType(file) == FILE_TYPE_DISK
            && GetFileInformationByHandleEx(
                file,
                FileNameInfo,
                info.as_mut_ptr().cast(),
                size_of_val(&info) as u32,
            ) != 0
    };
    if !named {
        return None;
    }
    let units = (info[0] as usize / 2).min((info.len() - 1) * 2);
    // SAFETY: two units to each dword behind the first.
    let path = unsafe { std::slice::from_raw_parts(info.as_ptr().add(1).cast::<u16>(), units) };
    path.rsplit(|&unit| unit == u16::from(b'\\')).next().map(String::from_utf16_lossy)
}

/// Notes how a `ReadFile` ended, before the title hears of it. Its last error
/// stays as it is.
fn read_ended(file: *mut c_void, buffer: *mut u8, len: u32, done: i32) {
    use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
    thread_local! {
        static REFUSED: std::cell::Cell<RefusedRead> =
            const { std::cell::Cell::new(RefusedRead::NONE) };
    }
    if done != 0 {
        if REFUSED.get().times != 0 {
            REFUSED.set(RefusedRead::NONE);
        }
        return;
    }
    // SAFETY: plain call.
    let error = unsafe { GetLastError() };
    let refused = REFUSED.get().after((file as usize, buffer as usize, len), error);
    REFUSED.set(refused);
    if refused.times == 0 {
        return;
    }
    static LINES: AtomicU32 = AtomicU32::new(0);
    if refused.worth_a_line(error) && LINES.fetch_add(1, Ordering::Relaxed) < REFUSED_LINES {
        tracing::warn!(
            times = refused.times,
            error,
            len,
            name = ?file_name_of(file).unwrap_or_default(),
            "ReadFile: Windows refused a read of a file, and the game asks for the same piece again (times: in a row)"
        );
    }
    if refused.worth_a_nap() && read_refused_nap() {
        std::thread::sleep(REFUSED_NAP);
    }
    // SAFETY: plain call.
    unsafe { SetLastError(error) };
}

pub extern "system" fn ReadFile(
    file: *mut c_void,
    buffer: *mut u8,
    len: u32,
    read: *mut u32,
    overlapped: *mut c_void,
) -> i32 {
    use windows_sys::Win32::Foundation::{ERROR_IO_PENDING, GetLastError, SetLastError};
    let host_read = host!("kernel32.dll", "ReadFile": HostReadFileFn);
    if overlapped.is_null()
        && !buffer.is_null()
        && !read.is_null()
        && bounces(len as usize, file_read_fast(), read_bounce())
    {
        note_large_bounce(len);
        if let Some(done) = try_read_file_bounced(file, buffer, len, read, host_read) {
            read_ended(file, buffer, len, done);
            return done;
        }
    }
    // Opened before the read; the consumers of the bytes are told once they
    // are in, whether the read succeeded or failed (part may be written).
    let written = xiaohu_gpu::kernel_write_begins(buffer as usize, len as usize);
    if !overlapped.is_null() && xiaohu_gpu::hitch_waits() {
        // SAFETY: caller passed a live `OVERLAPPED` structure for overlapped `ReadFile`.
        let h_event = (unsafe {
            (*(overlapped as *const windows_sys::Win32::System::IO::OVERLAPPED)).hEvent
        } as usize)
            & !1usize;
        let key = if h_event != 0 { h_event } else { file as usize };
        xiaohu_gpu::hitch_wait_signalled(key, xiaohu_gpu::WaitSignaller::File);
    }
    let (done, error) = {
        // The kernel's write into a page that is not mapped fails the read
        // with no fault a handler could wait out: no change of the runtime's
        // takes a view under these bytes away meanwhile (a view is taken
        // away whole and mapped again to change one page of it, `xmem.rs`).
        // A read that completes later (overlapped) is not held.
        let _held = xiaohu_gpu::title_memory_reading(buffer as usize, len as usize);
        let _hitch = xiaohu_gpu::hitch_file_read_of(xiaohu_gpu::FileReadSource::ReadFile);
        let done = host_read(file, buffer, len, read, overlapped);
        // SAFETY: plain call.
        (done, unsafe { GetLastError() })
    };
    // An overlapped read still under way gets its bytes later, and nothing
    // here sees it end: its consumers are told now, before the bytes are in.
    // The title's callers read synchronously, so any such read says that
    // premise is wrong (said with their count, at each power of two).
    if done == 0 && error == ERROR_IO_PENDING {
        static PENDING: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = PENDING.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if n.is_power_of_two() {
            tracing::warn!(
                n,
                len,
                buffer = format_args!("{:#x}", buffer as usize),
                "ReadFile: an overlapped read into title memory completes later; its consumers are told before its bytes are in"
            );
        }
    }
    xiaohu_gpu::kernel_wrote(written);
    // The title reads the read's own error, not one of the telling's.
    // SAFETY: plain call.
    unsafe { SetLastError(error) };
    read_ended(file, buffer, len, done);
    done
}

/// The bytes a `fread` of `count` items of `size` asks for, or `None`
/// where the product overflows `usize`.
fn fread_total(size: usize, count: usize) -> Option<usize> {
    size.checked_mul(count)
}

/// The host CRT reads large requests straight into the caller's buffer
/// through the kernel, whose write fails on a guarded block instead of
/// faulting into the guard. So the bytes are read beside, a chunk at a time
/// (a caller may ask for far more than the file holds), and copied in from
/// user mode, where a guarded block faults into the guard like the title's
/// own writes. Returns the items read, as the CRT does; the bytes of a
/// partial last item are copied too, as the CRT leaves them.
pub extern "C" fn fread(buffer: *mut u8, size: usize, count: usize, stream: File) -> usize {
    let crt_read = host!("ucrtbase.dll", "fread": extern "C" fn(*mut u8, usize, usize, File) -> usize);
    let read = |buffer, size, count, stream| {
        let _hitch = xiaohu_gpu::hitch_file_read_of(xiaohu_gpu::FileReadSource::Fread);
        crt_read(buffer, size, count, stream)
    };
    // An overflowing request goes to the CRT as-is, like the null-buffer
    // case below, never through the chunked copy with a saturated total:
    // saturating to `usize::MAX` would stream the whole file past the
    // caller's buffer where the CRT's own arithmetic wraps instead.
    let Some(total) = fread_total(size, count) else {
        return read(buffer, size, count, stream);
    };
    if buffer.is_null() || total == 0 {
        // The CRT's own checks and answer (EINVAL, or nothing to read).
        return read(buffer, size, count, stream);
    }
    const CHUNK: usize = 1 << 20;
    thread_local! {
        static BESIDE: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let cap = total.min(CHUNK);
    let read_into = |beside: &mut Vec<u8>| {
        if beside.len() < cap {
            if beside.capacity() < cap {
                let extra = cap - beside.len();
                beside.reserve_exact(extra);
            }
            beside.resize(cap, 0);
        }
        let mut done = 0;
        while done < total {
            let want = (total - done).min(CHUNK);
            let n = read(beside.as_mut_ptr(), 1, want, stream);
            if n > 0 {
                // Opened before the copy; the consumers are told once the bytes
                // are in.
                let written = xiaohu_gpu::kernel_write_begins(buffer as usize + done, n);
                // SAFETY: the caller's buffer holds `size * count` bytes, and
                // `done + n` is at most that.
                unsafe { std::ptr::copy_nonoverlapping(beside.as_ptr(), buffer.add(done), n) };
                xiaohu_gpu::kernel_wrote(written);
                done += n;
            }
            if n < want {
                break;
            }
        }
        if beside.capacity() > CHUNK {
            beside.clear();
            beside.shrink_to(CHUNK);
        }
        done / size
    };
    BESIDE
        .try_with(|cell| match cell.try_borrow_mut() {
            Ok(mut beside) => read_into(&mut beside),
            Err(_) => read_into(&mut vec![0u8; cap]),
        })
        .unwrap_or_else(|_| read_into(&mut vec![0u8; cap]))
}

pub extern "C" fn fopen(path: *const c_char, mode: *const c_char) -> File {
    match narrow(path) {
        Some(p) => host!("ucrtbase.dll", "_wfopen": extern "C" fn(*const u16, *const u16) -> File)(
            p.as_ptr(),
            widen(mode).as_ptr(),
        ),
        None => {
            host!("ucrtbase.dll", "fopen": extern "C" fn(*const c_char, *const c_char) -> File)(
                path, mode,
            )
        }
    }
}

pub extern "C" fn fopen_s(out: *mut File, path: *const c_char, mode: *const c_char) -> i32 {
    match narrow(path) {
        Some(p) => {
            host!("ucrtbase.dll", "_wfopen_s": extern "C" fn(*mut File, *const u16, *const u16) -> i32)(
                out,
                p.as_ptr(),
                widen(mode).as_ptr(),
            )
        }
        None => {
            host!("ucrtbase.dll", "fopen_s": extern "C" fn(*mut File, *const c_char, *const c_char) -> i32)(
                out, path, mode,
            )
        }
    }
}

/// `_open(path, flags[, mode])` is variadic; on x64 the optional integer
/// travels in the same register either way, so it is passed on as is.
pub extern "C" fn _open(path: *const c_char, flags: i32, mode: i32) -> i32 {
    match narrow(path) {
        Some(p) => host!("ucrtbase.dll", "_wopen": extern "C" fn(*const u16, i32, i32) -> i32)(
            p.as_ptr(),
            flags,
            mode,
        ),
        None => host!("ucrtbase.dll", "_open": extern "C" fn(*const c_char, i32, i32) -> i32)(
            path, flags, mode,
        ),
    }
}

/// See [`_open`]; used by libHttpClient.
pub extern "C" fn _wopen(path: *const u16, flags: i32, mode: i32) -> i32 {
    let p = wide(path);
    host!("ucrtbase.dll", "_wopen": extern "C" fn(*const u16, i32, i32) -> i32)(
        p.ptr(),
        flags,
        mode,
    )
}

pub extern "C" fn _wstat64(path: *const u16, stat: *mut c_void) -> i32 {
    let p = wide(path);
    host!("ucrtbase.dll", "_wstat64": extern "C" fn(*const u16, *mut c_void) -> i32)(p.ptr(), stat)
}

pub extern "C" fn _stat64i32(path: *const c_char, stat: *mut c_void) -> i32 {
    match narrow(path) {
        Some(p) => {
            host!("ucrtbase.dll", "_wstat64i32": extern "C" fn(*const u16, *mut c_void) -> i32)(
                p.as_ptr(),
                stat,
            )
        }
        None => {
            host!("ucrtbase.dll", "_stat64i32": extern "C" fn(*const c_char, *mut c_void) -> i32)(
                path, stat,
            )
        }
    }
}

pub extern "C" fn remove(path: *const c_char) -> i32 {
    match narrow(path) {
        Some(p) => host!("ucrtbase.dll", "_wremove": extern "C" fn(*const u16) -> i32)(p.as_ptr()),
        None => host!("ucrtbase.dll", "remove": extern "C" fn(*const c_char) -> i32)(path),
    }
}

pub extern "C" fn _wchmod(path: *const u16, mode: i32) -> i32 {
    let p = wide(path);
    host!("ucrtbase.dll", "_wchmod": extern "C" fn(*const u16, i32) -> i32)(p.ptr(), mode)
}

pub extern "C" fn _wutime64(path: *const u16, times: *mut c_void) -> i32 {
    let p = wide(path);
    host!("ucrtbase.dll", "_wutime64": extern "C" fn(*const u16, *mut c_void) -> i32)(
        p.ptr(),
        times,
    )
}

// The C++ library: `std::basic_filebuf::open` goes through `_Fiopen`.

const FIOPEN: &str = "?_Fiopen@std@@YAPEAU_iobuf@@PEBDHH@Z";
const FIOPEN_WIDE: &str = "?_Fiopen@std@@YAPEAU_iobuf@@PEB_WHH@Z";

/// `_Fiopen(const wchar_t* path, ios_base::openmode, int protection)`.
extern "C" fn fiopen_wide(path: *const u16, mode: i32, protection: i32) -> File {
    let p = wide(path);
    host!("msvcp140.dll", "?_Fiopen@std@@YAPEAU_iobuf@@PEB_WHH@Z": extern "C" fn(*const u16, i32, i32) -> File)(
        p.ptr(),
        mode,
        protection,
    )
}

/// `_Fiopen(const char* path, ios_base::openmode, int protection)`.
extern "C" fn fiopen(path: *const c_char, mode: i32, protection: i32) -> File {
    match narrow(path) {
        Some(p) => {
            host!("msvcp140.dll", "?_Fiopen@std@@YAPEAU_iobuf@@PEB_WHH@Z": extern "C" fn(*const u16, i32, i32) -> File)(
                p.as_ptr(),
                mode,
                protection,
            )
        }
        None => {
            host!("msvcp140.dll", "?_Fiopen@std@@YAPEAU_iobuf@@PEBDHH@Z": extern "C" fn(*const c_char, i32, i32) -> File)(
                path, mode, protection,
            )
        }
    }
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "files",
        dlls: &[
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-file-*",
            "api-ms-win-core-processenvironment-*",
            "ucrtbase.dll",
            "api-ms-win-crt-stdio-*",
            "api-ms-win-crt-filesystem-*",
            "api-ms-win-crt-time-*",
            "msvcp140.dll",
        ],
        exports: vec![
            hle_export!(ReadFile),
            hle_export!(WriteFile),
            hle_export!(fread),
            hle_export!(CreateFileW),
            hle_export!(CreateFileA),
            hle_export!(CreateFile2),
            hle_export!(DeleteFileA),
            hle_export!(DeleteFileW),
            hle_export!(RemoveDirectoryW),
            hle_export!(SetFileAttributesW),
            hle_export!(GetFileAttributesA),
            hle_export!(CreateDirectoryW),
            hle_export!(GetFileAttributesW),
            hle_export!(GetFileAttributesExW),
            hle_export!(GetDiskFreeSpaceExW),
            hle_export!(GetDiskFreeSpaceW),
            hle_export!(FindFirstFileW),
            hle_export!(FindFirstFileExW),
            hle_export!(MoveFileExW),
            hle_export!(SetCurrentDirectoryA),
            hle_export!(_wfopen),
            hle_export!(_wfopen_s),
            hle_export!(_wfsopen),
            hle_export!(fopen),
            hle_export!(fopen_s),
            hle_export!(_open),
            hle_export!(_wopen),
            hle_export!(_wstat64),
            hle_export!(_stat64i32),
            hle_export!(remove),
            hle_export!(_wchmod),
            hle_export!(_wutime64),
            crate::hle_export!(FIOPEN, fiopen),
            crate::hle_export!(FIOPEN_WIDE, fiopen_wide),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn dot_dot_stops_at_the_root() {
        assert_eq!(
            clean_tail(&w(r"\..\..\Windows\win.ini")),
            w(r"\Windows\win.ini")
        );
        assert_eq!(clean_tail(&w("..")), w(r"\"));
        assert_eq!(clean_tail(&w(r"\a\..\..\b")), w(r"\b"));
    }

    #[test]
    fn separators_and_dots_are_cleaned() {
        assert_eq!(clean_tail(&w("a/./b/../c")), w(r"\a\c"));
        assert_eq!(clean_tail(&w(r"\\a\\\b")), w(r"\a\b"));
    }

    #[test]
    fn the_root_and_trailing_separators() {
        assert_eq!(clean_tail(&w("")), w(r"\"));
        assert_eq!(clean_tail(&w(r"\")), w(r"\"));
        assert_eq!(clean_tail(&w(r"\dir\")), w(r"\dir\"));
        assert_eq!(clean_tail(&w("name")), w(r"\name"));
    }

    #[test]
    fn verbatim_paths_clean_the_same_way() {
        assert_eq!(
            verbatim(&w(r"C:\games\title\"), &w(r"\..\x")),
            w(r"\\?\C:\games\title\x")
        );
        assert_eq!(
            verbatim(&w(r"\\server\share"), &w(r"a\..\b")),
            w(r"\\?\UNC\server\share\b")
        );
    }

    /// A short path's `..` stops at the drive's root, as a verbatim one's
    /// does: it does not reach the host folders above the root.
    #[test]
    fn a_short_path_cannot_climb_out_of_its_root() {
        let root = w(r"C:\games\title");
        let mut want = w(r"C:\games\title\Windows\win.ini");
        want.push(0);
        assert_eq!(
            rewrite_with_root(&root, false, &w(r"\..\..\Windows\win.ini")),
            want
        );
        let mut want = w(r"C:\games\title\x");
        want.push(0);
        assert_eq!(rewrite_with_root(&root, false, &w(r"a\..\..\x")), want);
    }

    /// Components of dots and spaces other than exactly `.` and `..` (`.. `,
    /// `.. .`, `...`, `. `) are names to `clean_tail`. Win32's own parsing
    /// of the short path does not take them for a parent either: in the
    /// middle they stay names, at the end their trailing dots and spaces go
    /// and they name the folder they are in. Either way the host path stays
    /// in the drive's folder; the verbatim form, which Win32 does not parse,
    /// keeps them as the same names.
    #[test]
    fn dots_and_spaces_do_not_climb_out_in_win32_parsing() {
        use windows_sys::Win32::Storage::FileSystem::GetFullPathNameW;
        let full = |path: &[u16]| {
            let mut buf = vec![0u16; 1024];
            // SAFETY: `path` is NUL-terminated and `buf` holds its length.
            let n = unsafe {
                GetFullPathNameW(
                    path.as_ptr(),
                    buf.len() as u32,
                    buf.as_mut_ptr(),
                    std::ptr::null_mut(),
                )
            };
            assert!(n > 0 && (n as usize) < buf.len());
            String::from_utf16(&buf[..n as usize]).unwrap()
        };
        let root = r"C:\games\title";
        for tail in [
            r"\.. \x",
            r"\.. .\x",
            r"\...\x",
            r"\. \x",
            r"\.. \.. \.. \x",
            r"\.. ",
            r"\.. .",
            r"\...",
            r"\a\.. \..\..\x",
            r"\..\.. \..\x",
        ] {
            let host = full(&rewrite_with_root(&w(root), false, &w(tail)));
            assert!(
                host.eq_ignore_ascii_case(root)
                    || host
                        .to_ascii_lowercase()
                        .starts_with(&format!("{}\\", root.to_ascii_lowercase())),
                "{tail:?} became {host:?}"
            );
            let verbatim = String::from_utf16(&verbatim(&w(root), &w(tail))).unwrap();
            assert!(
                verbatim.starts_with(r"\\?\C:\games\title"),
                "{tail:?} became {verbatim:?}"
            );
            assert!(
                !verbatim.split('\\').skip(4).any(|p| p == "." || p == ".."),
                "{verbatim:?}"
            );
        }
    }

    fn utf16(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn from_zutf16(w: &[u16]) -> String {
        assert_eq!(w.last(), Some(&0), "translated path must be NUL-terminated");
        assert!(
            !w[..w.len() - 1].contains(&0),
            "translated path must contain exactly one NUL, at the end"
        );
        String::from_utf16_lossy(&w[..w.len() - 1])
    }

    #[test]
    fn rewrite_normal_and_relative_paths() {
        let root = utf16(r"C:\Games\Title");
        assert_eq!(
            from_zutf16(&rewrite_with_root(&root, false, &utf16(r"\data\foo.rpf"))),
            r"C:\Games\Title\data\foo.rpf"
        );
        assert_eq!(
            from_zutf16(&rewrite_with_root(&root, false, &utf16("foo.rpf"))),
            r"C:\Games\Title\foo.rpf"
        );
        assert_eq!(
            from_zutf16(&rewrite_with_root(&root, false, &utf16(""))),
            r"C:\Games\Title\"
        );
        // Bare drive root already ends with `\`, so relative `G:foo` must not double it.
        let drive_root = utf16(r"C:\");
        assert_eq!(
            from_zutf16(&rewrite_with_root(&drive_root, false, &utf16("foo.rpf"))),
            r"C:\foo.rpf"
        );
    }

    #[test]
    fn rewrite_verbatim_and_unc_roots_without_double_prefix() {
        // Already-verbatim host root must not become `\\?\\\?\C:\...`.
        let vroot = utf16(r"\\?\C:\Games\Title");
        assert_eq!(
            from_zutf16(&rewrite_with_root(
                &vroot,
                true,
                &utf16(r"\data/sub\file.bin")
            )),
            r"\\?\C:\Games\Title\data\sub\file.bin"
        );

        // UNC host root must become `\\?\UNC\server\share\...`, not `\\?\\\server\...`.
        let unc_root = utf16(r"\\server\share\Title");
        assert_eq!(
            from_zutf16(&rewrite_with_root(
                &unc_root,
                true,
                &utf16(r"\data\file.bin")
            )),
            r"\\?\UNC\server\share\Title\data\file.bin"
        );

        // Bare drive root in verbatim mode must preserve the trailing `\` so it names
        // the root directory rather than the raw volume device `\\?\C:`.
        let drive_root = utf16(r"C:\");
        assert_eq!(
            from_zutf16(&rewrite_with_root(&drive_root, true, &utf16(""))),
            r"\\?\C:\"
        );
        assert_eq!(
            from_zutf16(&rewrite_with_root(&drive_root, true, &utf16(r"\"))),
            r"\\?\C:\"
        );

        // `..` resolves inside the virtual drive root without escaping above it.
        let root = utf16(r"C:\Games\Title");
        assert_eq!(
            from_zutf16(&rewrite_with_root(&root, true, &utf16(r"\a\..\b/./c"))),
            r"\\?\C:\Games\Title\b\c"
        );
        assert_eq!(
            from_zutf16(&rewrite_with_root(&root, true, &utf16(r"\..\..\escape"))),
            r"\\?\C:\Games\Title\escape"
        );
    }

    #[test]
    fn verbatim_directory_tails_keep_the_separator_and_exact_nul() {
        let root = utf16(r"C:\");
        for (tail, expected) in [
            (r"\data\", r"\\?\C:\data\"),
            ("/data/", r"\\?\C:\data\"),
            (r"\data\file.bin", r"\\?\C:\data\file.bin"),
        ] {
            let mut expected = utf16(expected);
            expected.push(0);
            assert_eq!(
                rewrite_with_root(&root, true, &utf16(tail)),
                expected,
                "tail {tail:?}"
            );
        }
    }

    #[test]
    fn long_path_boundary_accounts_for_inserted_separator() {
        let root = utf16(r"C:\Games\Title");
        // Without a leading separator, rewriting inserts `\`, reaching exactly `LONG`.
        let tail_len = LONG - root.len() - 1;
        let tail_str = "a".repeat(tail_len);
        let rewritten = from_zutf16(&rewrite_with_root(&root, false, &utf16(&tail_str)));
        assert!(
            rewritten.starts_with(r"\\?\"),
            "expected verbatim prefix at length {}, got {rewritten}",
            root.len() + 1 + tail_len
        );
        assert_eq!(rewritten, format!(r"\\?\C:\Games\Title\{tail_str}"));
    }

    #[test]
    fn mount_at_translates_wide_and_narrow_and_skips_unmounted() {
        // Use a dedicated drive letter unlikely to collide with host drives.
        mount_at('Q', Path::new(r"C:\XiaohuTestRoot"));
        assert!(translate(&utf16(r"A:\windows\win.ini")).is_none());
        let wide_out = translate(&utf16(r"q:\data\pack.rpf")).expect("mounted Q:");
        assert_eq!(from_zutf16(&wide_out), r"C:\XiaohuTestRoot\data\pack.rpf");

        let unmounted = std::ffi::CString::new(r"A:\windows\win.ini").unwrap();
        assert!(narrow(unmounted.as_ptr()).is_none());
        let mounted = std::ffi::CString::new(r"Q:\data\pack.rpf").unwrap();
        let narrow_out = narrow(mounted.as_ptr()).expect("narrow Q:");
        assert_eq!(from_zutf16(&narrow_out), r"C:\XiaohuTestRoot\data\pack.rpf");
    }

    #[test]
    #[ignore = "benchmark"]
    fn benchmark_translate_and_narrow_fast_path() {
        use std::time::Instant;

        mount_at('Q', Path::new(r"C:\XiaohuTestRoot"));
        let iters = 1_000_000u32;
        let unmounted_w = utf16(r"A:\Windows\System32\kernel32.dll");
        let mounted_w = utf16(r"Q:\data\levels\world\textures.rpf");
        let unmounted_a = std::ffi::CString::new(r"A:\Windows\System32\kernel32.dll").unwrap();
        let mounted_a = std::ffi::CString::new(r"Q:\data\levels\world\textures.rpf").unwrap();

        let time = |name: &str, f: &dyn Fn() -> Option<Vec<u16>>| {
            let t = Instant::now();
            for _ in 0..iters {
                std::hint::black_box(f());
            }
            eprintln!("{name}: {:?}", t.elapsed());
        };
        time("wide unmounted", &|| translate(&unmounted_w));
        time("wide mounted", &|| translate(&mounted_w));
        time("narrow unmounted", &|| narrow(unmounted_a.as_ptr()));
        time("narrow mounted", &|| narrow(mounted_a.as_ptr()));
    }

    #[test]
    fn an_overflowing_fread_request_has_no_total() {
        assert_eq!(super::fread_total(4, 1024), Some(4096));
        assert_eq!(super::fread_total(0, usize::MAX), Some(0));
        assert_eq!(super::fread_total(usize::MAX, 2), None);
        assert_eq!(super::fread_total(usize::MAX / 2 + 1, 2), None);
    }

    #[test]
    fn file_read_fast_controls_buffered_open_resolution() {
        // Default off: exact legacy behavior.
        assert!(!title_io::resolve_buffered(None, None, false));
        assert!(title_io::resolve_buffered(Some("1"), None, false));
        assert!(title_io::resolve_buffered(None, Some("1"), false));
        assert!(!title_io::resolve_buffered(Some("0"), None, false));

        // XIAOHU_FILE_READ_FAST=1 enables buffered read-only opens unless explicitly turned off.
        assert!(title_io::resolve_buffered(None, None, true));
        assert!(title_io::resolve_buffered(Some("1"), None, true));
        assert!(!title_io::resolve_buffered(Some("0"), None, true));
        assert!(!title_io::resolve_buffered(None, Some("off"), true));
        assert!(!title_io::resolve_buffered(None, Some("false"), true));
        // XIAOHU_FILE_BUFFERED takes precedence over VICTORY_FILE_BUFFERED when both are set.
        assert!(!title_io::resolve_buffered(Some("1"), Some("0"), false));
        assert!(title_io::resolve_buffered(Some("0"), Some("1"), false));
        assert!(!title_io::resolve_buffered(Some("1"), Some("off"), true));

        // Read-only non-overlapped strips NO_BUFFERING | RANDOM_ACCESS; writable and overlapped stay untouched.
        const GENERIC_READ: u32 = 0x8000_0000;
        const GENERIC_WRITE: u32 = 0x4000_0000;
        const NO_BUFFERING: u32 = 0x2000_0000;
        const RANDOM_ACCESS: u32 = 0x1000_0000;
        const OVERLAPPED: u32 = 0x4000_0000;
        assert_eq!(
            title_io::sent(GENERIC_READ, NO_BUFFERING | RANDOM_ACCESS, true),
            0
        );
        assert_eq!(
            title_io::sent(GENERIC_READ, NO_BUFFERING | RANDOM_ACCESS, false),
            NO_BUFFERING | RANDOM_ACCESS
        );
        assert_eq!(
            title_io::sent(GENERIC_READ | GENERIC_WRITE, NO_BUFFERING, true),
            NO_BUFFERING
        );
        assert_eq!(
            title_io::sent(GENERIC_READ, OVERLAPPED | NO_BUFFERING, true),
            OVERLAPPED | NO_BUFFERING
        );
    }

    #[test]
    fn a_refused_read_is_said_at_powers_of_two_and_waits_from_the_64th_on() {
        let asked = (4, 0x1000, 512);
        let mut refused = RefusedRead::NONE;
        let (mut said, mut naps) = (Vec::new(), 0);
        for _ in 0..100 {
            refused = refused.after(asked, 23);
            if refused.worth_a_line(23) {
                said.push(refused.times);
            }
            naps += u32::from(refused.worth_a_nap());
        }
        assert_eq!(said, [1, 2, 4, 8, 16, 32, 64]);
        assert_eq!(naps, 37);
        // Another read counts anew; the end of a file and a read still under
        // way are no refusals.
        assert_eq!(refused.after((4, 0x2000, 512), 23).times, 1);
        assert_eq!(refused.after(asked, 38), RefusedRead::NONE);
        assert_eq!(refused.after(asked, 997), RefusedRead::NONE);
    }

    #[test]
    fn a_page_guarded_again_is_said_only_when_it_lasts() {
        let mut refused = RefusedRead::NONE;
        let said: Vec<u32> = (0..200)
            .filter_map(|_| {
                refused = refused.after((4, 0x1000, 512), 998);
                refused.worth_a_line(998).then_some(refused.times)
            })
            .collect();
        assert_eq!(said, [64, 128]);
    }

    #[test]
    fn a_noted_read_keeps_its_error_and_an_open_file_has_a_name() {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
        let path = std::env::temp_dir().join(format!("xiaohu-refused-{}.bin", std::process::id()));
        let file = std::fs::File::create(&path).unwrap();
        let handle = file.as_raw_handle();
        let mut into = [0u8; 16];
        let began = std::time::Instant::now();
        for _ in 0..66 {
            // SAFETY: plain calls.
            unsafe { SetLastError(23) };
            read_ended(handle, into.as_mut_ptr(), 16, 0);
            assert_eq!(unsafe { GetLastError() }, 23);
        }
        // The last three waited 10 ms each.
        assert!(began.elapsed() >= REFUSED_NAP * 2);
        assert_eq!(file_name_of(handle), path.file_name().map(|n| n.to_string_lossy().into_owned()));
        assert_eq!(file_name_of(std::ptr::null_mut()), None);
        drop(file);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn aligned_bounce_preserves_page_alignment_and_trims_oversized() {
        let mut bounce = AlignedBounce::empty();
        let p1 = bounce.ensure(123).expect("alloc 4 KiB");
        assert_eq!((p1 as usize) % READFILE_BOUNCE_ALIGN, 0);
        assert_eq!(bounce.cap, READFILE_BOUNCE_ALIGN);
        // Reuse within capacity keeps same buffer.
        let p2 = bounce.ensure(4096).expect("reuse 4 KiB");
        assert_eq!(p1, p2);
        bounce.trim();
        assert_eq!(bounce.cap, READFILE_BOUNCE_ALIGN);
        // Oversized allocation (> READFILE_BOUNCE_RETAIN) is trimmed after use.
        let p3 = bounce
            .ensure(READFILE_BOUNCE_RETAIN + 1)
            .expect("alloc > retain");
        assert_eq!((p3 as usize) % READFILE_BOUNCE_ALIGN, 0);
        assert!(bounce.cap > READFILE_BOUNCE_RETAIN);
        bounce.trim();
        assert_eq!(bounce.cap, 0);
    }

    #[test]
    fn only_the_switch_sends_large_reads_through_the_buffer() {
        let large = 271 << 20;
        assert!(bounces(4096, true, false) && bounces(READFILE_BOUNCE_MAX, true, false));
        assert!(!bounces(READFILE_BOUNCE_MAX + 1, true, false) && !bounces(large, true, false));
        assert!(!bounces(4096, false, false));
        assert!(bounces(large, true, true) && bounces(large, false, true));
        assert!(!bounces(0, true, true));
    }

    #[test]
    fn a_large_read_in_pieces_gives_the_same_bytes_count_and_position() {
        use std::io::{Seek, SeekFrom};
        use std::os::windows::io::AsRawHandle;
        use std::sync::atomic::{AtomicU32, Ordering};
        use windows_sys::Win32::Foundation::{ERROR_CRC, GetLastError, SetLastError};

        let path =
            std::env::temp_dir().join(format!("xiaohu-files-pieces-{}.bin", std::process::id()));
        // Two whole pieces and a bit; no two pieces alike.
        let size = 2 * READFILE_BOUNCE_MAX + 37;
        let payload: Vec<u8> = (0..size).map(|i| (i ^ (i >> 8) ^ (i >> 17)) as u8).collect();
        std::fs::write(&path, &payload).unwrap();
        let mut file = std::fs::File::open(&path).unwrap();
        let host_read = host!("kernel32.dll", "ReadFile": HostReadFileFn);
        let mut bounce = AlignedBounce::empty();

        // Past the end of the file: all there is, and success.
        let mut into = vec![0xCCu8; size + 100];
        let asked = into.len() as u32;
        let mut got = 0u32;
        let handle = file.as_raw_handle();
        let ok = read_file_bounced_with(handle, into.as_mut_ptr(), asked, &mut got, &mut bounce, host_read);
        assert_eq!((ok, got as usize), (Some(1), size));
        assert!(into[..size] == payload[..]);
        assert!(into[size..].iter().all(|&b| b == 0xCC));
        // The large buffer is not kept.
        assert_eq!(bounce.cap, 0);

        // The second piece fails: so does the read, from where it began.
        static CALLS: AtomicU32 = AtomicU32::new(0);
        extern "system" fn second_fails(
            file: *mut c_void,
            buffer: *mut u8,
            len: u32,
            read: *mut u32,
            overlapped: *mut c_void,
        ) -> i32 {
            if CALLS.fetch_add(1, Ordering::Relaxed) == 1 {
                // SAFETY: plain call.
                unsafe { SetLastError(ERROR_CRC) };
                return 0;
            }
            host!("kernel32.dll", "ReadFile": HostReadFileFn)(file, buffer, len, read, overlapped)
        }
        file.seek(SeekFrom::Start(5)).unwrap();
        let bad = read_file_bounced_with(handle, into.as_mut_ptr(), asked, &mut got, &mut bounce, second_fails);
        // SAFETY: plain call.
        assert_eq!((bad, got, unsafe { GetLastError() }), (Some(0), 0, ERROR_CRC));
        assert_eq!(file.stream_position().unwrap(), 5);

        drop(file);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn bounced_readfile_copies_exact_bytes_and_preserves_errors() {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{ERROR_INVALID_HANDLE, GetLastError, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_NO_BUFFERING;

        let path = std::env::temp_dir().join(format!(
            "xiaohu-files-bounce-{}.bin",
            std::process::id()
        ));
        let payload: Vec<u8> = (0..8192usize).map(|i| ((i * 31 + 7) & 0xff) as u8).collect();
        std::fs::write(&path, &payload).unwrap();

        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_NO_BUFFERING)
            .open(&path)
            .unwrap();
        let host_read = host!("kernel32.dll", "ReadFile": HostReadFileFn);
        let mut bounce = AlignedBounce::empty();

        // Destination deliberately misaligned (+1 byte) to prove 4 KiB-aligned
        // bounce satisfies FILE_FLAG_NO_BUFFERING while delivering exact bytes.
        let mut backing = vec![0xCCu8; 4097];
        let mut got = 0u32;
        let ok = read_file_bounced_with(
            file.as_raw_handle(),
            unsafe { backing.as_mut_ptr().add(1) },
            4096,
            &mut got,
            &mut bounce,
            host_read,
        );
        assert_eq!(ok, Some(1));
        assert_eq!(got, 4096);
        assert_eq!(&backing[1..4097], &payload[..4096]);
        assert_eq!(backing[0], 0xCC);

        // Read second 4 KiB block, then EOF returns 0 bytes.
        let ok2 = read_file_bounced_with(
            file.as_raw_handle(),
            unsafe { backing.as_mut_ptr().add(1) },
            4096,
            &mut got,
            &mut bounce,
            host_read,
        );
        assert_eq!(ok2, Some(1));
        assert_eq!(got, 4096);
        assert_eq!(&backing[1..4097], &payload[4096..8192]);

        let ok3 = read_file_bounced_with(
            file.as_raw_handle(),
            unsafe { backing.as_mut_ptr().add(1) },
            4096,
            &mut got,
            &mut bounce,
            host_read,
        );
        assert_eq!(ok3, Some(1));
        assert_eq!(got, 0);

        // Invalid handle preserves Win32 error and writes 0 bytes.
        let mut err_buf = [0xAAu8; 64];
        let mut err_got = 99u32;
        let bad = read_file_bounced_with(
            INVALID_HANDLE_VALUE,
            err_buf.as_mut_ptr(),
            64,
            &mut err_got,
            &mut bounce,
            host_read,
        );
        assert_eq!(bad, Some(0));
        assert_eq!(err_got, 0);
        assert_eq!(unsafe { GetLastError() }, ERROR_INVALID_HANDLE);
        assert!(err_buf.iter().all(|&b| b == 0xAA));

        drop(file);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn root_wide_preserves_verbatim_drive_root_and_scans_stop_at_path_cap() {
        let root = root_wide(Path::new(r"\\?\D:\"));
        assert_eq!(String::from_utf16_lossy(&root), r"\\?\D:\");
        let trimmed = root_wide(Path::new(r"\\?\D:\game\\"));
        assert_eq!(String::from_utf16_lossy(&trimmed), r"\\?\D:\game");

        let unterminated_wide = vec![b'A' as u16; PATH_CAP + 8];
        let w = wide(unterminated_wide.as_ptr());
        assert!(w.1.is_none(), "wide scan over PATH_CAP must bail out cleanly");

        let unterminated_narrow = vec![b'A' as c_char; PATH_CAP + 8];
        assert!(narrow(unterminated_narrow.as_ptr()).is_none());
    }
}
