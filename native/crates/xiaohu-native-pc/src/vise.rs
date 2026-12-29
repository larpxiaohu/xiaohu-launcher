//! Optional runtime integration for VISE (`vise_core.dll`, core runtime ABI 1.1).
//!
//! Disabled by default. When explicitly enabled by the user (`XIAOHU_NATIVE_VISE=1` or a
//! `VISE/enabled` marker beside `nxiaohu.exe`), this module:
//! - refuses a conflicting local `xinput1_4.dll` proxy (Windows System32 XInput stays active),
//! - validates the running Native executable against trusted `xiaohu-native-maker` metadata
//!   and its live PE32+ headers (no hardcoded executable hash or fixed image size),
//! - ensures a generated-image sibling VISE profile exists without modifying the user's
//!   original VISE profiles,
//! - propagates `VISE_GAME_DIR` from the selected game folder when unset, and
//! - bootstraps the user's `vise_core.dll` via `vise_core_set_game_image` + `vise_core_bootstrap`.
//!
//! Any missing file, profile mismatch, or unsupported ABI is logged clearly and skipped so
//! vanilla Native startup is never broken.

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY, PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY, VirtualQuery,
};
use xiaohu_native_pe::layout::{self, read_u32};

use crate::title;

const ENV_ENABLE: &str = "XIAOHU_NATIVE_VISE";
const ENV_DIR: &str = "XIAOHU_NATIVE_VISE_DIR";
const ENV_GAME_DIR: &str = "VISE_GAME_DIR";
const DEFAULT_DIR_NAME: &str = "VISE";
const ENABLE_MARKER: &str = "enabled";
const CORE_DLL: &str = "vise_core.dll";
const XINPUT_PROXY: &str = "xinput1_4.dll";
const GENERATED_PROFILE_PREFIX: &str = "xiaohu-native-";
const PROFILE_SCHEMA_V1: &str = "vise.profile.v1";

/// Upper bound on how much larger `nxiaohu.exe` (`SizeOfImage`) may be than the original
/// console executable (`.pcdata` + `.pctext` add ~24 KiB in current builds).
const MAX_NATIVE_IMAGE_GROWTH: u32 = 16 * 1024 * 1024;

type SetGameImageFn = unsafe extern "C" fn(*const c_void, u64);
type BootstrapFn = unsafe extern "C" fn(*const u16) -> i32;
type ShutdownFn = unsafe extern "C" fn();

/// Stored `vise_core_shutdown` address if VISE started cleanly (0 otherwise).
static SHUTDOWN_FN: AtomicUsize = AtomicUsize::new(0);

#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetEnvironmentVariableW(name: *const u16, value: *const u16) -> i32;
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum OptIn {
    Disabled,
    Enabled(PathBuf),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PeIdentity {
    coff_timestamp: u32,
    size_of_image: u32,
}

#[derive(Clone, Copy, Debug)]
struct BuildExpectation<'a> {
    build_hash_hex: &'a str,
    original_size_of_image: u32,
    original_timestamp: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProfileMeta {
    schema: String,
    build: String,
    executable: String,
    pe_image_size: u32,
    coff_timestamp: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ProfileOutcome {
    AlreadyMatched(PathBuf),
    Generated { source: PathBuf, generated: PathBuf },
}

fn wide_str(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn read_u16(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

fn resolve_opt_in(program_dir: &Path, env_enable: Option<&str>, env_dir: Option<&str>) -> OptIn {
    let root = env_dir
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| program_dir.join(DEFAULT_DIR_NAME));

    match env_enable.map(str::trim).filter(|value| !value.is_empty()) {
        Some(val)
            if val.eq_ignore_ascii_case("0")
                || val.eq_ignore_ascii_case("off")
                || val.eq_ignore_ascii_case("false")
                || val.eq_ignore_ascii_case("no") =>
        {
            OptIn::Disabled
        }
        Some(val)
            if val.eq_ignore_ascii_case("1")
                || val.eq_ignore_ascii_case("on")
                || val.eq_ignore_ascii_case("true")
                || val.eq_ignore_ascii_case("yes") =>
        {
            OptIn::Enabled(root)
        }
        Some(other) => {
            tracing::warn!(
                "vise: unrecognized {ENV_ENABLE} value '{other}'; keeping VISE disabled"
            );
            OptIn::Disabled
        }
        None => {
            if root.join(ENABLE_MARKER).exists() {
                OptIn::Enabled(root)
            } else {
                OptIn::Disabled
            }
        }
    }
}

fn is_readable_protection(protect: u32) -> bool {
    const GUARD_OR_NOCACHE: u32 = 0x300;
    let base = protect & !GUARD_OR_NOCACHE;
    matches!(
        base,
        PAGE_READONLY
            | PAGE_READWRITE
            | PAGE_WRITECOPY
            | PAGE_EXECUTE_READ
            | PAGE_EXECUTE_READWRITE
            | PAGE_EXECUTE_WRITECOPY
    )
}

/// Parses COFF timestamp and `SizeOfImage` from a 4 KiB PE32+ image header slice.
fn parse_pe_identity(head: &[u8]) -> Result<PeIdentity, &'static str> {
    if head.len() < 0x1000 {
        return Err("mapped PE header shorter than 4 KiB");
    }
    if head.get(0..2) != Some(b"MZ") {
        return Err("missing DOS MZ signature");
    }
    let file = layout::file_header_offset(head).ok_or("invalid e_lfanew")?;
    let opt = layout::optional_header_offset(head).ok_or("invalid optional header offset")?;
    if file < 4 || head.get(file - 4..file) != Some(b"PE\0\0") {
        return Err("missing PE signature");
    }
    if read_u16(head, file) != Some(0x8664) {
        return Err("mapped image is not AMD64");
    }
    if read_u16(head, opt) != Some(0x020B) {
        return Err("mapped image is not PE32+");
    }
    let coff_timestamp = read_u32(head, file + 4).ok_or("missing COFF timestamp")?;
    let size_of_image = read_u32(head, opt + 56).ok_or("missing SizeOfImage")?;
    if size_of_image < 0x1000 {
        return Err("implausible SizeOfImage");
    }
    Ok(PeIdentity {
        coff_timestamp,
        size_of_image,
    })
}

/// Reads the live PE32+ header of the running executable mapped at `base`.
fn read_mapped_pe_identity(base: usize) -> Result<PeIdentity, &'static str> {
    if base == 0 {
        return Err("null image base");
    }
    let mut mbi = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: `VirtualQuery` safely probes process address space without dereferencing `base`.
    let queried = unsafe {
        VirtualQuery(
            base as *const c_void,
            &mut mbi,
            size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    if queried != size_of::<MEMORY_BASIC_INFORMATION>() {
        return Err("VirtualQuery failed on mapped image base");
    }
    if mbi.State != MEM_COMMIT || !is_readable_protection(mbi.Protect) {
        return Err("mapped image header is not committed readable memory");
    }
    let region_base = mbi.BaseAddress as usize;
    let offset = base
        .checked_sub(region_base)
        .ok_or("base outside queried region")?;
    if mbi.RegionSize.saturating_sub(offset) < 0x1000 {
        return Err("readable header region shorter than 4 KiB");
    }
    // SAFETY: `VirtualQuery` verified at least 4 KiB of committed readable memory at `base`.
    let head = unsafe { std::slice::from_raw_parts(base as *const u8, 0x1000) };
    parse_pe_identity(head)
}

fn validate_build_compatibility(
    pe: PeIdentity,
    expected: BuildExpectation<'_>,
) -> Result<(), String> {
    if !expected.build_hash_hex.eq_ignore_ascii_case(title::BUILD) {
        return Err(format!(
            "unsupported game build hash '{}' (expected '{}')",
            expected.build_hash_hex,
            title::BUILD
        ));
    }
    if pe.coff_timestamp != expected.original_timestamp {
        return Err(format!(
            "PE COFF timestamp mismatch: mapped={:#010x}, original={:#010x}",
            pe.coff_timestamp, expected.original_timestamp
        ));
    }
    if pe.size_of_image < expected.original_size_of_image {
        return Err(format!(
            "mapped SizeOfImage ({:#x}) is smaller than original executable ({:#x})",
            pe.size_of_image, expected.original_size_of_image
        ));
    }
    let growth = pe.size_of_image - expected.original_size_of_image;
    if growth > MAX_NATIVE_IMAGE_GROWTH {
        return Err(format!(
            "mapped SizeOfImage growth ({growth:#x} bytes) exceeds safe Native limit"
        ));
    }
    Ok(())
}

/// Parses `profiles_dir` from `vise.ini` if present, rejecting unsafe paths.
fn resolve_profiles_dir(root: &Path) -> PathBuf {
    let default = root.join("profiles");
    let Ok(contents) = std::fs::read_to_string(root.join("vise.ini")) else {
        return default;
    };
    for raw_line in contents.lines() {
        let line = raw_line.split(['#', ';']).next().unwrap_or("").trim();
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("profiles_dir") {
            continue;
        }
        let val = val.trim().trim_matches('"').trim_matches('\'').trim();
        if val.is_empty() {
            continue;
        }
        let rel = Path::new(val);
        let safe = rel.components().all(|c| matches!(c, Component::Normal(_)));
        if safe {
            return root.join(rel);
        }
        tracing::warn!("vise: ignoring unsafe profiles_dir '{val}' in vise.ini");
        break;
    }
    default
}

/// Locates the byte range `(value_start, value_end)` of a top-level JSON object member.
fn find_top_level_json_value(json: &str, target_key: &str) -> Option<(usize, usize)> {
    let bytes = json.as_bytes();
    let mut i = skip_ws(bytes, 0);
    if bytes.get(i) != Some(&b'{') {
        return None;
    }
    i += 1;
    loop {
        i = skip_ws(bytes, i);
        match bytes.get(i)? {
            b'}' => return None,
            b',' => {
                i += 1;
                continue;
            }
            b'"' => {}
            _ => return None,
        }
        let (key, next) = parse_json_string(bytes, i)?;
        i = skip_ws(bytes, next);
        if bytes.get(i) != Some(&b':') {
            return None;
        }
        i = skip_ws(bytes, i + 1);
        let val_start = i;
        let val_end = skip_json_value(bytes, val_start)?;
        if key == target_key {
            return Some((val_start, val_end));
        }
        i = val_end;
    }
}

fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

fn parse_json_string(bytes: &[u8], start: usize) -> Option<(String, usize)> {
    if bytes.get(start) != Some(&b'"') {
        return None;
    }
    let mut out = String::new();
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => return Some((out, i + 1)),
            b'\\' => {
                i += 1;
                let esc = *bytes.get(i)?;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    _ => return None,
                }
                i += 1;
            }
            b if b < 0x20 => return None,
            _ => {
                let ch = std::str::from_utf8(&bytes[i..]).ok()?.chars().next()?;
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    None
}

fn skip_json_value(bytes: &[u8], start: usize) -> Option<usize> {
    let first = *bytes.get(start)?;
    match first {
        b'"' => {
            let mut i = start + 1;
            while i < bytes.len() {
                match bytes[i] {
                    b'"' => return Some(i + 1),
                    b'\\' => i = i.checked_add(2)?,
                    _ => i += 1,
                }
            }
            None
        }
        b'{' | b'[' => {
            let mut depth = 0usize;
            let mut in_str = false;
            let mut i = start;
            while i < bytes.len() {
                if in_str {
                    match bytes[i] {
                        b'"' => in_str = false,
                        b'\\' => i = i.checked_add(1)?,
                        _ => {}
                    }
                } else {
                    match bytes[i] {
                        b'"' => in_str = true,
                        b'{' | b'[' => depth += 1,
                        b'}' | b']' => {
                            depth = depth.checked_sub(1)?;
                            if depth == 0 {
                                return Some(i + 1);
                            }
                        }
                        _ => {}
                    }
                }
                i += 1;
            }
            None
        }
        _ => {
            let mut i = start;
            while i < bytes.len()
                && !matches!(bytes[i], b',' | b'}' | b']')
                && !bytes[i].is_ascii_whitespace()
            {
                i += 1;
            }
            (i > start).then_some(i)
        }
    }
}

fn parse_u32_field(raw: &str) -> Option<u32> {
    let unquoted = raw.trim().trim_matches('"');
    if let Some(hex) = unquoted
        .strip_prefix("0x")
        .or_else(|| unquoted.strip_prefix("0X"))
    {
        u32::from_str_radix(hex, 16).ok()
    } else {
        unquoted.parse::<u32>().ok()
    }
}

fn parse_profile_meta(json: &str) -> Option<ProfileMeta> {
    let str_field = |key: &str| -> Option<String> {
        let (s, e) = find_top_level_json_value(json, key)?;
        let (val, end) = parse_json_string(json.as_bytes(), s)?;
        (end == e).then_some(val)
    };
    let schema = str_field("schema")?;
    if schema != PROFILE_SCHEMA_V1 {
        return None;
    }
    let build = str_field("build")?;
    if build.is_empty() {
        return None;
    }
    let executable = str_field("executable")?;
    let (ps, pe) = find_top_level_json_value(json, "pe_image_size")?;
    let pe_image_size = parse_u32_field(&json[ps..pe])?;
    if pe_image_size == 0 {
        return None;
    }
    let (ts, te) = find_top_level_json_value(json, "coff_timestamp")?;
    let coff_timestamp = parse_u32_field(&json[ts..te])?;
    // Sanity-check that the profile actually declares a hooks object.
    let (hs, _) = find_top_level_json_value(json, "hooks")?;
    if json.as_bytes().get(hs) != Some(&b'{') {
        return None;
    }
    Some(ProfileMeta {
        schema,
        build,
        executable,
        pe_image_size,
        coff_timestamp,
    })
}

fn escape_json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn rewrite_profile_for_native(
    source_json: &str,
    exe_name: &str,
    native_image_size: u32,
) -> Option<String> {
    let (exe_s, exe_e) = find_top_level_json_value(source_json, "executable")?;
    let (sz_s, sz_e) = find_top_level_json_value(source_json, "pe_image_size")?;
    let mut edits = [
        (exe_s, exe_e, escape_json_string(exe_name)),
        (sz_s, sz_e, native_image_size.to_string()),
    ];
    edits.sort_by_key(|(start, _, _)| *start);
    let mut out = String::with_capacity(source_json.len() + 32);
    out.push_str(&source_json[..edits[0].0]);
    out.push_str(&edits[0].2);
    out.push_str(&source_json[edits[0].1..edits[1].0]);
    out.push_str(&edits[1].2);
    out.push_str(&source_json[edits[1].1..]);
    Some(out)
}

fn sanitize_build_filename(build: &str) -> String {
    let cleaned: String = build
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "unknown".to_owned()
    } else {
        cleaned
    }
}

/// Ensures VISE has a profile describing the generated Native executable without altering
/// the user's original VISE profile files.
fn ensure_native_profile(
    profiles_dir: &Path,
    exe_name: &str,
    pe: PeIdentity,
    original_size_of_image: u32,
) -> Result<ProfileOutcome, String> {
    let entries = std::fs::read_dir(profiles_dir).map_err(|e| {
        format!(
            "cannot read VISE profiles directory {}: {e}",
            profiles_dir.display()
        )
    })?;
    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        })
        .collect();
    paths.sort();

    let mut original_match: Option<(PathBuf, ProfileMeta, String)> = None;
    for path in paths {
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let lower = file_name.to_ascii_lowercase();
        if lower.ends_with(".schema.json")
            || lower.starts_with("natives.")
            || lower.starts_with(GENERATED_PROFILE_PREFIX)
        {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Some(meta) = parse_profile_meta(&raw) else {
            continue;
        };
        if meta.coff_timestamp != pe.coff_timestamp {
            continue;
        }
        if meta.pe_image_size == pe.size_of_image {
            return Ok(ProfileOutcome::AlreadyMatched(path));
        }
        if meta.pe_image_size == original_size_of_image && original_match.is_none() {
            original_match = Some((path, meta, raw));
        }
    }

    let Some((source_path, meta, raw)) = original_match else {
        return Err(format!(
            "no compatible VISE profile in {} matches COFF timestamp {:#010x} and image size {:#x} (or original {:#x})",
            profiles_dir.display(),
            pe.coff_timestamp,
            pe.size_of_image,
            original_size_of_image
        ));
    };

    let rewritten = rewrite_profile_for_native(&raw, exe_name, pe.size_of_image)
        .ok_or_else(|| format!("failed to rewrite profile {}", source_path.display()))?;
    let generated_name = format!(
        "{GENERATED_PROFILE_PREFIX}{}.json",
        sanitize_build_filename(&meta.build)
    );
    let generated_path = profiles_dir.join(generated_name);
    let unchanged = std::fs::read_to_string(&generated_path).is_ok_and(|cur| cur == rewritten);
    if !unchanged {
        std::fs::write(&generated_path, rewritten).map_err(|e| {
            format!(
                "failed to write Native VISE profile {}: {e}",
                generated_path.display()
            )
        })?;
    }
    Ok(ProfileOutcome::Generated {
        source: source_path,
        generated: generated_path,
    })
}

fn ensure_vise_game_dir(game_dir: &Path) {
    let already_set = std::env::var_os(ENV_GAME_DIR).is_some_and(|val| !val.is_empty());
    if already_set {
        return;
    }
    let name = wide_str(ENV_GAME_DIR);
    let value = wide_path(game_dir);
    // SAFETY: Win32 `SetEnvironmentVariableW` safely updates the process PEB environment.
    let ok = unsafe { SetEnvironmentVariableW(name.as_ptr(), value.as_ptr()) } != 0;
    if ok {
        tracing::info!("vise: set {ENV_GAME_DIR}={}", game_dir.display());
    } else {
        tracing::warn!("vise: failed to set {ENV_GAME_DIR}");
    }
}

#[derive(Debug, PartialEq, Eq)]
enum BootstrapError {
    LoadFailed(String),
    MissingExports,
    BootstrapRejected,
}

/// Loads `core_dll`, verifies required ABI exports, hands off the mapped image, and starts VISE.
fn load_and_bootstrap(
    core_dll: &Path,
    root: &Path,
    base: usize,
    image_size: u32,
) -> Result<(), BootstrapError> {
    let wide_dll = wide_path(core_dll);
    // SAFETY: Searches only `vise_core.dll`'s own directory and System32.
    let module: HMODULE = unsafe {
        LoadLibraryExW(
            wide_dll.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if module.is_null() {
        return Err(BootstrapError::LoadFailed(
            std::io::Error::last_os_error().to_string(),
        ));
    }

    // SAFETY: `module` is a live handle to `vise_core.dll`; symbol names are NUL-terminated.
    let (set_sym, boot_sym, shut_sym) = unsafe {
        (
            GetProcAddress(module, c"vise_core_set_game_image".as_ptr().cast()),
            GetProcAddress(module, c"vise_core_bootstrap".as_ptr().cast()),
            GetProcAddress(module, c"vise_core_shutdown".as_ptr().cast()),
        )
    };

    let (Some(set_sym), Some(boot_sym)) = (set_sym, boot_sym) else {
        // SAFETY: Unload incompatible DLL before returning.
        unsafe { FreeLibrary(module) };
        return Err(BootstrapError::MissingExports);
    };

    // SAFETY: Function signatures match VISE `core_runtime.h` (`VISE_CALL` / `__cdecl` on x64).
    let set_game_image: SetGameImageFn =
        unsafe { std::mem::transmute::<*const c_void, SetGameImageFn>(set_sym as *const c_void) };
    let bootstrap: BootstrapFn =
        unsafe { std::mem::transmute::<*const c_void, BootstrapFn>(boot_sym as *const c_void) };

    let wide_root = wide_path(root);
    // SAFETY: `base` and `image_size` describe the mapped main executable that stays alive
    // for the lifetime of the process; `wide_root` is NUL-terminated UTF-16.
    unsafe { set_game_image(base as *const c_void, u64::from(image_size)) };
    let started = unsafe { bootstrap(wide_root.as_ptr()) };
    if started != 1 {
        return Err(BootstrapError::BootstrapRejected);
    }
    if let Some(shut) = shut_sym {
        SHUTDOWN_FN.store(shut as *const c_void as usize, Ordering::Release);
    }
    Ok(())
}

/// Starts optional VISE integration after Xiaohu Native setup succeeds and before the
/// game's own entry point executes. Never aborts normal startup.
pub(crate) fn start(
    program_dir: &Path,
    game_dir: &Path,
    base: usize,
    original_hash: [u8; 32],
    original_size_of_image: u32,
    original_timestamp: u32,
) {
    let env_enable = std::env::var(ENV_ENABLE).ok();
    let env_dir = std::env::var(ENV_DIR).ok();
    let root = match resolve_opt_in(program_dir, env_enable.as_deref(), env_dir.as_deref()) {
        OptIn::Disabled => return,
        OptIn::Enabled(root) => root,
    };

    if program_dir.join(XINPUT_PROXY).exists() || root.join(XINPUT_PROXY).exists() {
        tracing::warn!(
            "vise: local {XINPUT_PROXY} proxy detected; skipping VISE (remove it so Windows System32 XInput stays in use)"
        );
        return;
    }

    let core_dll = root.join(CORE_DLL);
    if !core_dll.is_file() {
        tracing::warn!(
            "vise: {} not found; skipping VISE and continuing normal Native startup",
            core_dll.display()
        );
        return;
    }

    let pe = match read_mapped_pe_identity(base) {
        Ok(pe) => pe,
        Err(why) => {
            tracing::warn!(
                "vise: could not inspect mapped executable PE headers ({why}); skipping VISE"
            );
            return;
        }
    };

    let build_hash_hex: String = original_hash.iter().map(|b| format!("{b:02x}")).collect();
    let expectation = BuildExpectation {
        build_hash_hex: &build_hash_hex,
        original_size_of_image,
        original_timestamp,
    };
    if let Err(why) = validate_build_compatibility(pe, expectation) {
        tracing::warn!("vise: build compatibility check failed ({why}); skipping VISE");
        return;
    }

    let exe_name = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "nxiaohu.exe".to_owned());
    let profiles_dir = resolve_profiles_dir(&root);
    match ensure_native_profile(&profiles_dir, &exe_name, pe, original_size_of_image) {
        Ok(ProfileOutcome::AlreadyMatched(path)) => {
            tracing::info!("vise: using existing Native profile {}", path.display());
        }
        Ok(ProfileOutcome::Generated { source, generated }) => {
            tracing::info!(
                "vise: prepared Native profile {} from {} (original untouched)",
                generated.display(),
                source.display()
            );
        }
        Err(why) => {
            tracing::warn!("vise: {why}; skipping VISE");
            return;
        }
    }

    ensure_vise_game_dir(game_dir);

    match load_and_bootstrap(&core_dll, &root, base, pe.size_of_image) {
        Ok(()) => {
            xiaohu_native_input::set_vise_enabled(true);
            tracing::info!(
                "vise: bootstrapped from {} (base={base:#x}, size={:#x})",
                root.display(),
                pe.size_of_image
            );
        }
        Err(BootstrapError::LoadFailed(err)) => {
            tracing::warn!(
                "vise: failed to load {} ({err}); continuing without VISE",
                core_dll.display()
            );
        }
        Err(BootstrapError::MissingExports) => {
            tracing::warn!(
                "vise: {} is missing required bootstrap exports (unsupported VISE ABI); continuing without VISE",
                core_dll.display()
            );
        }
        Err(BootstrapError::BootstrapRejected) => {
            tracing::warn!(
                "vise: vise_core_bootstrap returned 0 from {}; continuing without VISE",
                root.display()
            );
        }
    }
}

/// Shuts down VISE cleanly on process exit (called outside the OS loader lock).
pub(crate) fn shut_down() {
    let addr = SHUTDOWN_FN.swap(0, Ordering::AcqRel);
    if addr != 0 {
        // SAFETY: Valid `vise_core_shutdown` export resolved from `vise_core.dll`, called
        // outside the OS loader lock during `system::ending`.
        let shutdown: ShutdownFn = unsafe { std::mem::transmute::<usize, ShutdownFn>(addr) };
        let _ = std::panic::catch_unwind(|| unsafe { shutdown() });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "xiaohu-vise-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_profile(executable: &str, image_size: u32, timestamp: &str) -> String {
        format!(
            "{{\n  \"schema\": \"vise.profile.v1\",\n  \"build\": \"1.0.2.1\",\n  \"executable\": \"{executable}\",\n  \"pe_image_size\": {image_size},\n  \"coff_timestamp\": \"{timestamp}\",\n  \"hooks\": {{\n    \"script_tick\": {{ \"rva\": \"0x03DE2550\" }}\n  }}\n}}\n"
        )
    }

    #[test]
    fn opt_in_is_disabled_by_default_and_respects_env_and_marker() {
        let dir = temp_dir("optin");
        assert_eq!(resolve_opt_in(&dir, None, None), OptIn::Disabled);

        let vise_dir = dir.join("VISE");
        std::fs::create_dir_all(&vise_dir).unwrap();
        std::fs::write(vise_dir.join("enabled"), b"").unwrap();
        assert_eq!(
            resolve_opt_in(&dir, None, None),
            OptIn::Enabled(vise_dir.clone())
        );

        // Explicit disable overrides marker file.
        assert_eq!(resolve_opt_in(&dir, Some("0"), None), OptIn::Disabled);
        assert_eq!(resolve_opt_in(&dir, Some("off"), None), OptIn::Disabled);

        // Explicit enable with custom directory works without marker file.
        let custom = dir.join("custom-vise");
        assert_eq!(
            resolve_opt_in(&dir, Some("1"), Some(custom.to_str().unwrap())),
            OptIn::Enabled(custom)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pe_identity_reads_live_process_image_and_rejects_bad_headers() {
        // SAFETY: Current process executable is a valid mapped 64-bit Windows PE32+ image.
        let base = unsafe {
            windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null())
        } as usize;
        let pe = read_mapped_pe_identity(base).expect("current test exe PE header");
        assert!(pe.size_of_image >= 0x1000);

        assert!(read_mapped_pe_identity(0).is_err());
        assert!(parse_pe_identity(&[0u8; 0x1000]).is_err());
    }

    #[test]
    fn build_compatibility_rejects_unknown_hash_timestamp_or_shrunk_image() {
        let pe = PeIdentity {
            coff_timestamp: 0x6AF7_83D4,
            size_of_image: 0x0B07_3000,
        };
        let good = BuildExpectation {
            build_hash_hex: title::BUILD,
            original_size_of_image: 0x0B06_D000,
            original_timestamp: 0x6AF7_83D4,
        };
        assert!(validate_build_compatibility(pe, good).is_ok());

        let bad_hash = BuildExpectation {
            build_hash_hex: "0000",
            ..good
        };
        assert!(validate_build_compatibility(pe, bad_hash).is_err());

        let bad_ts = BuildExpectation {
            original_timestamp: 0x1234_5678,
            ..good
        };
        assert!(validate_build_compatibility(pe, bad_ts).is_err());

        let shrunk = PeIdentity {
            size_of_image: 0x0B06_C000,
            ..pe
        };
        assert!(validate_build_compatibility(shrunk, good).is_err());
    }

    #[test]
    fn generates_sibling_native_profile_without_modifying_original() {
        let dir = temp_dir("profile");
        let profiles = dir.join("profiles");
        std::fs::create_dir_all(&profiles).unwrap();
        let orig_path = profiles.join("1.0.2.1.json");
        let orig_content = sample_profile("game_scarlett_master.exe", 0x0B06_D000, "0x6AF783D4");
        std::fs::write(&orig_path, &orig_content).unwrap();

        let pe = PeIdentity {
            coff_timestamp: 0x6AF7_83D4,
            size_of_image: 0x0B07_3000,
        };
        let outcome =
            ensure_native_profile(&profiles, "nxiaohu.exe", pe, 0x0B06_D000).expect("profile");
        let generated_path = match outcome {
            ProfileOutcome::Generated { source, generated } => {
                assert_eq!(source, orig_path);
                generated
            }
            other => panic!("expected Generated, got {other:?}"),
        };

        // Original profile must remain byte-for-byte untouched.
        assert_eq!(std::fs::read_to_string(&orig_path).unwrap(), orig_content);

        // Generated sibling profile matches the dynamic Native executable size & name.
        let gen_raw = std::fs::read_to_string(&generated_path).unwrap();
        let meta = parse_profile_meta(&gen_raw).expect("valid generated profile");
        assert_eq!(meta.executable, "nxiaohu.exe");
        assert_eq!(meta.pe_image_size, 0x0B07_3000);
        assert_eq!(meta.coff_timestamp, 0x6AF7_83D4);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_or_mismatched_profiles_are_rejected() {
        let dir = temp_dir("bad-profile");
        let profiles = dir.join("profiles");
        std::fs::create_dir_all(&profiles).unwrap();
        std::fs::write(profiles.join("broken.json"), "{ not valid json").unwrap();
        std::fs::write(
            profiles.join("wrong-build.json"),
            sample_profile("game_scarlett_master.exe", 0x0B06_D000, "0x11111111"),
        )
        .unwrap();

        let pe = PeIdentity {
            coff_timestamp: 0x6AF7_83D4,
            size_of_image: 0x0B07_3000,
        };
        assert!(ensure_native_profile(&profiles, "nxiaohu.exe", pe, 0x0B06_D000).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn profiles_dir_in_vise_ini_rejects_traversal() {
        let dir = temp_dir("ini");
        std::fs::write(dir.join("vise.ini"), "profiles_dir = custom_profiles\n").unwrap();
        assert_eq!(resolve_profiles_dir(&dir), dir.join("custom_profiles"));

        std::fs::write(dir.join("vise.ini"), "profiles_dir = ..\\outside\n").unwrap();
        assert_eq!(resolve_profiles_dir(&dir), dir.join("profiles"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unsupported_vise_dll_abi_returns_missing_exports_cleanly() {
        let dir = temp_dir("abi");
        // System32 version.dll is a valid PE DLL that does not export VISE bootstrap symbols.
        let system_dll = Path::new(r"C:\Windows\System32\version.dll");
        assert!(system_dll.is_file());
        let err = load_and_bootstrap(system_dll, &dir, 0x1_4000_0000, 0x0B07_3000);
        assert_eq!(err, Err(BootstrapError::MissingExports));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn absent_vise_dll_returns_load_failed_cleanly() {
        let dir = temp_dir("absent");
        let missing = dir.join("vise_core.dll");
        let err = load_and_bootstrap(&missing, &dir, 0x1_4000_0000, 0x0B07_3000);
        assert!(matches!(err, Err(BootstrapError::LoadFailed(_))));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
