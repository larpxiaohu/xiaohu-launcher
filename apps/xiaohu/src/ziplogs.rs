//! `xiaohu zip-logs`: bundles the latest Xiaohu logs and settings into a
//! single `.zip`, with who the player is taken out of every text
//! ([`crate::privacy`]).

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

use crate::privacy::Mask;

/// Classic ZIP reserves the all-ones count as the ZIP64 sentinel.
const MAX_CLASSIC_ZIP_ENTRIES: usize = u16::MAX as usize - 1;
/// Classic ZIP reserves the all-ones 32-bit size/offset as the ZIP64 sentinel.
const MAX_CLASSIC_ZIP32_FIELD: u64 = u32::MAX as u64 - 1;

/// Every redaction of a text entry: the installation's folder in older loader
/// errors, then who the player is ([`Mask`]).
fn redact(input: &str, mask: &Mask) -> String {
    const PREFIX: &str = "Error: preparing ";
    let mut out = String::with_capacity(input.len());
    for line in input.split_inclusive('\n') {
        if let Some((before, rest)) = line.split_once(PREFIX) {
            let path = rest.split_once(": ").map_or(rest.trim_end_matches(['\r', '\n']), |(p, _)| p);
            if let Some((_, leaf)) = path.rsplit_once(['/', '\\'])
                && leaf.to_ascii_lowercase().ends_with(".dll")
            {
                out.push_str(before);
                out.push_str(PREFIX);
                out.push_str("<path> ");
                out.push_str(leaf);
                out.push_str(&rest[path.len()..]);
                continue;
            }
        }
        out.push_str(line);
    }
    mask.text(&out)
}

#[test]
fn legacy_prepare_error_keeps_only_the_dll_leaf() {
    let log = concat!(r"Error: preparing C:\Users\Jane Doe\my game\sample.dll: malformed image", "\r\n");
    assert_eq!(redact(log, &Mask::new(&[], &[])), "Error: preparing <path> sample.dll: malformed image\r\n");
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Chooses a fresh archive name without replacing an earlier diagnostic bundle.
fn next_zip_path(out_dir: &Path, stamp: u64) -> PathBuf {
    let first = out_dir.join(format!("xiaohu-v3-logs-{stamp}.zip"));
    if !first.exists() {
        return first;
    }
    for suffix in 1u64.. {
        let candidate = out_dir.join(format!("xiaohu-v3-logs-{stamp}-{suffix}.zip"));
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!("the finite directory cannot contain every u64 suffix")
}

/// Rejects entries whose size, or the running archive offset they push past
/// [`MAX_CLASSIC_ZIP32_FIELD`], cannot be represented in a classic zip, instead
/// of silently truncating them in the headers or writing a ZIP64 sentinel.
/// Pure: takes `(name, len)` pairs, no data. [`write_zip`] calls it first.
fn validate_zip_sizes(entries: &[(&str, usize)]) -> Result<()> {
    // The EOCD entry counts are 16-bit fields.
    ensure_zip_entry_count(entries.len())?;
    let mut offset: u64 = 0;
    // Central directory bytes: 46-byte header + name, per entry. The EOCD
    // central-directory size is a 32-bit field.
    let mut central: u64 = 0;
    for (name, len) in entries {
        let len = u64::try_from(*len).unwrap_or(u64::MAX);
        let name_len = u64::try_from(name.len()).unwrap_or(u64::MAX);
        // The local and central headers write the name length as u16.
        if name_len > u64::from(u16::MAX) {
            anyhow::bail!(
                "zip entry {name:?} has a name of {name_len} bytes, longer than u16::MAX ({})",
                u16::MAX
            );
        }
        // Local header (30 bytes) + name + data, the bytes this entry adds.
        // Saturating: a fabricated len near usize::MAX must not overflow here.
        let entry = 30u64.saturating_add(name_len).saturating_add(len);
        offset = offset.saturating_add(entry);
        central = central.saturating_add(46u64.saturating_add(name_len));
        if len > MAX_CLASSIC_ZIP32_FIELD || offset > MAX_CLASSIC_ZIP32_FIELD {
            anyhow::bail!(
                "zip entry {name:?} does not fit in a 32-bit zip (size {len} bytes, running offset {offset})"
            );
        }
    }
    // The EOCD central-directory size is a 32-bit field.
    if central > MAX_CLASSIC_ZIP32_FIELD {
        anyhow::bail!(
            "zip central directory would be {central} bytes, exceeding the classic ZIP32 limit ({})",
            MAX_CLASSIC_ZIP32_FIELD
        );
    }
    Ok(())
}

fn ensure_zip_entry_count(count: usize) -> Result<()> {
    if count > MAX_CLASSIC_ZIP_ENTRIES {
        anyhow::bail!(
            "zip has {count} entries; classic ZIP supports at most {MAX_CLASSIC_ZIP_ENTRIES}"
        );
    }
    Ok(())
}

/// Writes a standard uncompressed (Store) ZIP file containing `(name, bytes)` entries.
fn write_zip(dest: &Path, entries: &[(String, Vec<u8>)]) -> Result<()> {
    let sizes: Vec<(&str, usize)> = entries.iter().map(|(n, d)| (n.as_str(), d.len())).collect();
    validate_zip_sizes(&sizes)?;
    // create_new closes the race between choosing a free name and creating it.
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)
        .with_context(|| format!("creating {}", dest.display()))?;
    let mut central = Vec::new();
    let mut offset = 0u32;

    for (name, data) in entries {
        let name_bytes = name.as_bytes();
        let crc = crc32(data);
        // Checked above by validate_zip_sizes: both fit in u32.
        let size = u32::try_from(data.len()).expect("entry size validated before writing");

        // Local file header
        let mut local = Vec::with_capacity(30 + name_bytes.len());
        local.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        local.extend_from_slice(&20u16.to_le_bytes()); // version needed
        const UTF8_NAMES: u16 = 1 << 11;
        local.extend_from_slice(&UTF8_NAMES.to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes()); // method = Store
        local.extend_from_slice(&0u16.to_le_bytes()); // mod time
        local.extend_from_slice(&0u16.to_le_bytes()); // mod date
        local.extend_from_slice(&crc.to_le_bytes());
        local.extend_from_slice(&size.to_le_bytes());
        local.extend_from_slice(&size.to_le_bytes());
        local.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes()); // extra len
        local.extend_from_slice(name_bytes);

        f.write_all(&local)?;
        f.write_all(data)?;

        // Central directory header
        central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&UTF8_NAMES.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // method = Store
        central.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central.extend_from_slice(&0u16.to_le_bytes()); // mod date
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central.extend_from_slice(&0u16.to_le_bytes()); // disk start
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);

        // Checked above: the running offset cannot exceed u32::MAX.
        offset += u32::try_from(local.len() + data.len()).expect("entry size validated before writing");
    }

    let cd_offset = offset;
    // Checked above by validate_zip_sizes: fits in u32.
    let cd_size = u32::try_from(central.len()).expect("central directory size validated before writing");
    f.write_all(&central)?;

    // End of central directory record
    // Checked above by validate_zip_sizes: fits in u16.
    let count = u16::try_from(entries.len()).expect("entry count validated before writing");
    f.write_all(&0x0605_4B50u32.to_le_bytes())?;
    f.write_all(&0u16.to_le_bytes())?;
    f.write_all(&0u16.to_le_bytes())?;
    f.write_all(&count.to_le_bytes())?;
    f.write_all(&count.to_le_bytes())?;
    f.write_all(&cd_size.to_le_bytes())?;
    f.write_all(&cd_offset.to_le_bytes())?;
    f.write_all(&0u16.to_le_bytes())?;
    Ok(())
}

/// Writes an archive without losing a name if another collector wins the race.
fn write_zip_unique(out_dir: &Path, stamp: u64, entries: &[(String, Vec<u8>)]) -> Result<PathBuf> {
    write_zip_unique_with(out_dir, stamp, entries, write_zip)
}

fn write_zip_unique_with(
    out_dir: &Path,
    stamp: u64,
    entries: &[(String, Vec<u8>)],
    mut write: impl FnMut(&Path, &[(String, Vec<u8>)]) -> Result<()>,
) -> Result<PathBuf> {
    loop {
        let dest = next_zip_path(out_dir, stamp);
        match write(&dest, entries) {
            Ok(()) => return Ok(dest),
            Err(error)
                if error.chain().any(|cause| {
                    cause
                        .downcast_ref::<io::Error>()
                        .is_some_and(|io_error| io_error.kind() == io::ErrorKind::AlreadyExists)
                }) =>
            {
                // Another process created this candidate after next_zip_path checked it.
            }
            Err(error) => return Err(error),
        }
    }
}
/// The text of a log or settings file whatever its encoding: UTF-16 by its
/// byte order mark (LE or BE), UTF-8 without its mark, and anything else as
/// UTF-8 with the bytes that are not UTF-8 replaced, so no file is left out of
/// the zip for its encoding. A UTF-16 file cut off after an odd byte ends
/// in U+FFFD for it.
fn decode_text(bytes: &[u8]) -> String {
    let utf16 = |rest: &[u8], word: fn([u8; 2]) -> u16| {
        let words = rest.chunks_exact(2).map(|c| word([c[0], c[1]]));
        let mut text: String = char::decode_utf16(words)
            .map(|c| c.unwrap_or('\u{FFFD}'))
            .collect();
        if !rest.len().is_multiple_of(2) {
            text.push('\u{FFFD}');
        }
        text
    };
    let utf32 = |rest: &[u8], word: fn([u8; 4]) -> u32| {
        rest.chunks(4).map(|chunk| {
            chunk.try_into().ok().map(word).and_then(char::from_u32).unwrap_or(char::REPLACEMENT_CHARACTER)
        }).collect()
    };
    match bytes {
        [0xFF, 0xFE, 0, 0, rest @ ..] => utf32(rest, u32::from_le_bytes),
        [0, 0, 0xFE, 0xFF, rest @ ..] => utf32(rest, u32::from_be_bytes),
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes),
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// The most bytes one file gives to the zip, which is made in memory. A log is
/// a few MB; one with every debug line on can have gigabytes.
const TEXT_MOST: u64 = 16 << 20;
/// The same once the zip holds [`ZIP_PLENTY`].
const TEXT_MOST_LATE: u64 = 2 << 20;
const ZIP_PLENTY: usize = 256 << 20;
/// How much of the most is a long file's beginning, where a log names the
/// build, the PC and the switches. The rest is its end.
const TEXT_HEAD: u64 = 1 << 20;

/// The text of the file `path`. Of one longer than `most` bytes the first
/// `head` and the last, whole lines only (what is left of a cut line does not
/// show what must be masked in it), and between them a line that says so.
fn read_text(path: &Path, most: u64, head: u64) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    let len = file.metadata()?.len();
    let mut read = |from: u64, count: u64| -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        file.seek(SeekFrom::Start(from))?;
        Read::by_ref(&mut file).take(count).read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    if len <= most {
        return Ok(decode_text(&read(0, most)?));
    }
    let first = read(0, head)?;
    // The end is read as the byte order mark says, from the start of a character of 2 or 4 bytes.
    let mark = match first[..] {
        [0xFF, 0xFE, 0, 0, ..] | [0, 0, 0xFE, 0xFF, ..] => 4,
        [0xFF, 0xFE, ..] | [0xFE, 0xFF, ..] => 2,
        _ => 0,
    };
    let from = (len - (most - head)).next_multiple_of(4);
    let mut last = first[..mark].to_vec();
    last.extend(read(from, most - head)?);
    let (first, last) = (decode_text(&first), decode_text(&last));
    let first = &first[..first.rfind('\n').map_or(0, |i| i + 1)];
    let last = last.find('\n').map_or("", |i| &last[i + 1..]);
    Ok(format!(
        "{first}[... left out here: the middle of this file, which has {} KB; its last {} KB follow ...]\n{last}",
        len.div_ceil(1024),
        (most - head).div_ceil(1024),
    ))
}

fn add_text_file(
    entries: &mut Vec<(String, Vec<u8>)>,
    seen: &mut HashSet<String>,
    zip_name: String,
    path: &Path,
) {
    let mask = Mask::of_this_pc();
    if !seen.insert(zip_name.to_ascii_lowercase()) {
        return;
    }
    let held: usize = entries.iter().map(|(_, data)| data.len()).sum();
    let most = if held < ZIP_PLENTY { TEXT_MOST } else { TEXT_MOST_LATE };
    if let Ok(text) = read_text(path, most, TEXT_HEAD) {
        if text.contains('\0') {
            return; // Unrecognized wide or binary content cannot be reliably redacted.
        }
        let clean = redact(&text, mask);
        entries.push((zip_name, clean.into_bytes()));
    }
}

/// The controls file Xiaohu reads, the first of its places that is a file,
/// in the order `gameinput::mouse` tries them: `XIAOHU_CONTROLS_INI` /
/// `VICTORY_MNK_BINDINGS` (`explicit`, trimmed), `<home>\controls.ini`
/// (`home_dir`, where F1 -> Controls saves), `<root>\controls.ini`,
/// `<root>\data\7952987A\controls.ini`, `<bin>\controls.ini`, the working
/// folder's (`cwd`), then the folder of the title's `settings.ini`
/// (`settings_dir`: `<data>\7952987A` of the data folder Xiaohu uses).
fn controls_file(
    explicit: Option<&str>,
    home_dir: Option<&Path>,
    root: &Path,
    bin_dir: &Path,
    cwd: Option<&Path>,
    settings_dir: Option<&Path>,
) -> Option<PathBuf> {
    let explicit = explicit
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from);
    explicit
        .into_iter()
        .chain(home_dir.map(|d| d.join("controls.ini")))
        .chain([
            root.join("controls.ini"),
            root.join("data").join("7952987A").join("controls.ini"),
            bin_dir.join("controls.ini"),
        ])
        .chain(cwd.map(|d| d.join("controls.ini")))
        .chain(settings_dir.map(|d| d.join("controls.ini")))
        .find(|p| p.is_file())
}

/// The data folders to take each title's `crashes.log` and `settings.ini`
/// from: the one Xiaohu uses (`configured`: `XIAOHU_DATA_DIR` /
/// `VICTORY_DATA_DIR`, else the user's data folder), and without the
/// override (`env_set`) the portable `data` folder beside Xiaohu as well.
fn data_dirs(configured: Option<PathBuf>, env_set: bool, root: &Path) -> Vec<PathBuf> {
    let beside = root.join("data");
    match configured {
        Some(dir) if env_set || dir == beside => vec![dir],
        Some(dir) => vec![dir, beside],
        None => vec![beside],
    }
}

/// How the files begin that this program, its launchers and their diagnostics
/// write into a logs folder. What else lies there is another program's or the
/// player's own, and stays.
const OUR_LOGS: [&str; 11] = [
    "victory", "xiaohu", "play", "launcher", "shader-build", "last-run", "stack", "stall", "trigger-trace", "tester",
    "arc_",
];

/// Shared folders can contain unrelated text even under a familiar prefix.
/// Accept only fixed diagnostics and the names our writers generate.
fn is_log_text(path: &Path) -> bool {
    let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()) else { return false };
    if matches!(
        name.as_str(),
        "play.log" | "play.log.err" | "launcher-leftover.log" | "launcher-error.txt" | "last-run.txt"
            | "stacks.txt" | "stalls.log" | "trigger-trace.log"
    ) {
        return true;
    }
    let Some(stem) = name.strip_suffix(".log") else { return false };
    let stamp = if let Some(stamp) = stem.strip_prefix("shader-build-") {
        stamp
    } else {
        let Some(run) = stem.strip_prefix("xiaohu-v3-").or_else(|| stem.strip_prefix("victory-nvidia-")) else {
            return false;
        };
        let Some((stamp, pid)) = run.rsplit_once('-') else { return false };
        if pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        stamp
    };
    stamp.split_once('-').is_some_and(|(day, time)| {
        day.len() == 8 && time.len() == 6 && day.bytes().chain(time.bytes()).all(|b| b.is_ascii_digit())
    })
}

/// The name a log goes into the zip under, and its ending apart: between how
/// ours begin ([`OUR_LOGS`]) and the ending it can hold the player's name. No
/// `<user>` there, nor another character Windows refuses in a file's name: its
/// Explorer would not unpack the zip.
fn entry_name(name: &str, mask: &Mask) -> (String, String) {
    let small = name.to_ascii_lowercase();
    let head = OUR_LOGS.iter().filter(|ours| small.starts_with(**ours)).map(|ours| ours.len()).max().unwrap_or(0);
    let ending = [".log.err", ".log", ".txt"].iter().find(|e| small.ends_with(**e)).map_or(0, |e| e.len());
    let end = (name.len() - ending).max(head);
    let own: String = mask
        .text(&name[head..end])
        .chars()
        .filter(|c| !matches!(c, '<' | '>'))
        .map(|c| if c.is_control() || matches!(c, ':' | '"' | '/' | '\\' | '|' | '?' | '*') { '_' } else { c })
        .collect();
    (format!("{}{own}", &name[..head]), name[end..].to_owned())
}

/// The text files the layer keeps beside its compiled pipelines, which a
/// report on pipelines compiled again, drawn wrong or ending the game needs
/// and which are in no logs folder: the static samplers' order (Wine), the
/// pipelines lists, and what the driver's compiler was at when a run ended,
/// was found guilty of or crashed at under AMD's guard.
const PIPELINE_NOTES: [&str; 6] = [
    "static-samplers.txt",
    "quad-pipelines.txt",
    "drawn-pipelines.txt",
    "compiling.txt",
    "compile-crashes.txt",
    "warm-bad.txt",
];

/// What the layer writes into the data folder itself: which threads waited for
/// what when the game stood still, and that the graphics card was lost.
const DATA_NOTES: [&str; 3] = ["stalls.log", "device-removed.marker", "gpu-hang-seen.marker"];

/// Adds [`DATA_NOTES`] and each title's `crashes.log` and `settings.ini` from
/// `dirs`, the first folder that has one of a name.
fn add_data_files(
    entries: &mut Vec<(String, Vec<u8>)>,
    seen: &mut HashSet<String>,
    dirs: &[PathBuf],
) {
    for data_dir in dirs {
        for name in DATA_NOTES {
            let path = data_dir.join(name);
            // (`stalls.log` grows from run to run and nothing shortens it: [`read_text`].)
            if path.is_file() {
                add_text_file(entries, seen, format!("data/{name}"), &path);
            }
        }
        let Ok(rd) = fs::read_dir(data_dir) else { continue };
        for ent in rd.flatten() {
            let sub = ent.path();
            let title_id = ent.file_name().to_string_lossy().into_owned();
            // (Not a folder somebody named by hand, a copy of the saves for one.)
            if sub.is_dir() && title_id.len() == 8 && title_id.bytes().all(|b| b.is_ascii_hexdigit()) {
                for fname in ["crashes.log", "settings.ini"] {
                    let p = sub.join(fname);
                    if p.is_file() {
                        add_text_file(entries, seen, format!("data/{title_id}/{fname}"), &p);
                    }
                }
            }
        }
    }
}

/// The pipelines folders to look in, the one in use first: the folder
/// `xiaohu run` takes, `XIAOHU_PIPELINE_CACHE_DIR` (`env`) else
/// `pipeline_cache_dir` of the title's settings file (`setting`), read as
/// run reads them (`xiaohu_core::config::pipelines_override`); then
/// `pipelines` under the cache xiaohu uses (`cache`), and under the `cache`
/// folder beside xiaohu, which the launchers name.
fn pipeline_dirs(
    env: Option<&OsStr>,
    setting: Option<&str>,
    cache: Option<&Path>,
    root: &Path,
) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let explicit = xiaohu_core::config::pipelines_override(env, setting).map(|(dir, _)| dir);
    for dir in explicit
        .into_iter()
        .chain(cache.map(|c| c.join("pipelines")))
        .chain([root.join("cache").join("pipelines")])
    {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

/// Adds each of [`PIPELINE_NOTES`] from the first of `dirs` that has it,
/// as `cache/pipelines/<name>`.
fn add_pipeline_notes(
    entries: &mut Vec<(String, Vec<u8>)>,
    seen: &mut HashSet<String>,
    dirs: &[PathBuf],
) {
    for name in PIPELINE_NOTES {
        let found = dirs.iter().map(|dir| dir.join(name)).find(|p| p.is_file());
        if let Some(path) = found {
            add_text_file(entries, seen, format!("cache/pipelines/{name}"), &path);
        }
    }
}

/// How many of the launcher's run logs a folder gives to the zip. The launcher writes one at every start and nothing
/// removes them, so after months the zip of one crash held them all. As many as `victory.exe` keeps of its own.
const LAUNCHER_LOGS_MOST: usize = 10;

/// `logs` without the launcher's run logs but the newest [`LAUNCHER_LOGS_MOST`]: by the time of their last line, which
/// is the run that just ended, then by name, which holds the time of the start. The files themselves stay.
fn without_old_launcher_logs(mut logs: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut runs: Vec<(Option<SystemTime>, PathBuf)> = logs
        .iter()
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.to_ascii_lowercase().starts_with("victory-nvidia-"))
        })
        .map(|p| (fs::metadata(p).and_then(|m| m.modified()).ok(), p.clone()))
        .collect();
    runs.sort();
    runs.truncate(runs.len().saturating_sub(LAUNCHER_LOGS_MOST));
    logs.retain(|p| !runs.iter().any(|(_, old)| old == p));
    logs
}

fn add_logs(
    entries: &mut Vec<(String, Vec<u8>)>,
    seen: &mut HashSet<String>,
    cfg_logs_dir: Option<&Path>,
    root: &Path,
    bin_dir: &Path,
) {
    let root_logs = root.join("logs");
    let bin_logs = bin_dir.join("logs");
    let mut dirs: Vec<(PathBuf, &str)> = Vec::with_capacity(3);
    if let Some(dir) = cfg_logs_dir
        && dir != root_logs
        && dir != bin_logs
    {
        dirs.push((dir.to_path_buf(), "local/logs"));
    }
    dirs.push((root_logs, "logs"));
    dirs.push((bin_logs, "bin/logs"));

    for (dir, prefix) in dirs {
        if let Ok(rd) = fs::read_dir(&dir) {
            let logs = rd.flatten().map(|ent| ent.path()).filter(|p| p.is_file() && is_log_text(p)).collect();
            for p in without_old_launcher_logs(logs) {
                if let Some(name) = p.file_name().map(|n| n.to_string_lossy().into_owned()) {
                    let (name, ending) = entry_name(&name, Mask::of_this_pc());
                    let mut zip_name = format!("{prefix}/{name}{ending}");
                    // (Two files can have one name once the player's is out of it.)
                    let mut n = 2;
                    while seen.contains(&zip_name.to_ascii_lowercase()) {
                        zip_name = format!("{prefix}/{name}-{n}{ending}");
                        n += 1;
                    }
                    add_text_file(entries, seen, zip_name, &p);
                }
            }
        }
    }
}

#[cfg(test)]
mod launcher_stderr_tests {
    use super::{LAUNCHER_LOGS_MOST, add_logs};
    use std::collections::HashSet;

    #[test]
    fn only_the_newest_launcher_logs_are_packed_and_none_is_deleted() {
        let root = std::env::temp_dir().join(format!("xiaohu-zip-newest-{}", std::process::id()));
        let logs = root.join("logs");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&logs).unwrap();
        let name = |i: usize| format!("victory-nvidia-20261225-1200{i:02}-4{i:02}.log");
        let start = std::time::SystemTime::now() - std::time::Duration::from_secs(10_000);
        for i in 0..50 {
            std::fs::write(logs.join(name(i)), "run\n").unwrap();
            // The first of them ran longest: its last line is the newest of all.
            let ended = start + std::time::Duration::from_secs(if i == 0 { 9_000 } else { i as u64 });
            let file = std::fs::File::options().write(true).open(logs.join(name(i))).unwrap();
            file.set_modified(ended).unwrap();
        }
        for other in ["xiaohu-v3-20261225-120000-7.log", "shader-build-20261225-120000.log", "last-run.txt"] {
            std::fs::write(logs.join(other), "other\n").unwrap();
        }

        let mut entries = Vec::new();
        add_logs(&mut entries, &mut HashSet::new(), None, &root, &root.join("bin"));
        let mut packed: Vec<String> = entries.into_iter().map(|(name, _)| name).collect();
        packed.sort();
        let mut expected: Vec<String> = [0].into_iter().chain(50 - (LAUNCHER_LOGS_MOST - 1)..50).map(name).collect();
        expected.extend(["xiaohu-v3-20261225-120000-7.log", "shader-build-20261225-120000.log", "last-run.txt"].map(str::to_owned));
        let mut expected: Vec<String> = expected.into_iter().map(|name| format!("logs/{name}")).collect();
        expected.sort();
        assert_eq!(packed, expected);
        assert_eq!(std::fs::read_dir(&logs).unwrap().count(), 53, "nothing is deleted");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn collects_separate_launcher_stderr_and_preserves_each_log_directory() {
        let root = std::env::temp_dir().join(format!("xiaohu-zip-stderr-{}", std::process::id()));
        let bin = root.join("bin");
        let root_logs = root.join("logs");
        let bin_logs = bin.join("logs");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root_logs).unwrap();
        std::fs::create_dir_all(&bin_logs).unwrap();

        std::fs::write(root_logs.join("play.log"), b"stdout\n").unwrap();
        std::fs::write(root_logs.join("PLAY.LOG.ERR"), b"stderr\n").unwrap();
        std::fs::write(root_logs.join("unrelated.err"), b"not a log\n").unwrap();
        std::fs::write(root_logs.join("other.log.err"), b"not the launcher sidecar\n").unwrap();
        std::fs::write(bin_logs.join("play.log.err"), b"bin stderr\n").unwrap();

        let collect = || {
            let mut entries = Vec::new();
            let mut seen = HashSet::new();
            add_logs(&mut entries, &mut seen, None, &root, &bin);
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            entries
        };
        assert_eq!(
            collect(),
            vec![
                ("bin/logs/play.log.err".to_owned(), b"bin stderr\n".to_vec()),
                ("logs/PLAY.LOG.ERR".to_owned(), b"stderr\n".to_vec()),
                ("logs/play.log".to_owned(), b"stdout\n".to_vec()),
            ]
        );

        // After the launcher merges stderr into stdout, the ordinary log is
        // still collected and the now-absent sidecar contributes no entry.
        std::fs::write(root_logs.join("play.log"), b"stdout\nstderr\n").unwrap();
        std::fs::remove_file(root_logs.join("PLAY.LOG.ERR")).unwrap();
        assert_eq!(
            collect(),
            vec![
                ("bin/logs/play.log.err".to_owned(), b"bin stderr\n".to_vec()),
                ("logs/play.log".to_owned(), b"stdout\nstderr\n".to_vec()),
            ]
        );

        std::fs::remove_dir_all(root).unwrap();
    }
}

pub fn run() -> Result<()> {
    let exe = std::env::current_exe().context("locating Xiaohu executable")?;
    let bin_dir = exe.parent().unwrap_or_else(|| Path::new("."));
    let root = bin_dir.parent().unwrap_or(bin_dir);
    let cfg = xiaohu_core::Config::load().ok();

    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    // 1. Xiaohu v3 logs (%LOCALAPPDATA%\victory\logs\*.log,*.txt) plus portable logs\ and bin\logs\
    add_logs(
        &mut entries,
        &mut seen,
        cfg.as_ref().map(|c| c.logs_dir.as_path()),
        root,
        bin_dir,
    );
    let mut add_file = |zip_name: String, path: &Path| {
        add_text_file(&mut entries, &mut seen, zip_name, path);
    };

    // 2. victory-settings.txt (active settings file) + options.ini, BUILD.txt & controls.ini
    if let Some(settings_path) = xiaohu_core::config::find_settings_file() {
        add_file(xiaohu_core::config::SETTINGS_FILE_NAME.to_owned(), &settings_path);
    }
    for name in ["options.ini", "BUILD.txt"] {
        for base in [bin_dir, root] {
            let p = base.join(name);
            if p.is_file() {
                add_file(name.to_owned(), &p);
                break;
            }
        }
    }
    // The data folder Xiaohu uses, and whether `XIAOHU_DATA_DIR` /
    // `VICTORY_DATA_DIR` names it, read as Config::load reads the variable
    // (spaces and quotes trimmed, empty = unset).
    let configured = cfg.as_ref().map(|c| c.data_dir.clone());
    let env_set = xiaohu_core::config::env_path("XIAOHU_DATA_DIR").is_some()
        || xiaohu_core::config::env_path("VICTORY_DATA_DIR").is_some();
    let explicit = std::env::var("XIAOHU_CONTROLS_INI")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| std::env::var("VICTORY_MNK_BINDINGS").ok());
    let home_dir = xiaohu_core::config::home_dir().ok();
    let cwd = std::env::current_dir().ok();
    let settings_dir = configured.as_ref().map(|d| d.join("7952987A"));
    if let Some(controls) = controls_file(
        explicit.as_deref(),
        home_dir.as_deref(),
        root,
        bin_dir,
        cwd.as_deref(),
        settings_dir.as_deref(),
    ) {
        add_file("controls.ini".to_owned(), &controls);
    }

    // 3. data\stalls.log and the hang markers, data\*\crashes.log & settings.ini (from
    // Xiaohu/Victory data_dir, plus portable data\)
    add_data_files(&mut entries, &mut seen, &data_dirs(configured, env_set, root));

    // 4. the text files beside the compiled pipelines
    let env = std::env::var_os("XIAOHU_PIPELINE_CACHE_DIR")
        .filter(|v| xiaohu_core::config::pipelines_override(Some(v.as_os_str()), None).is_some())
        .or_else(|| std::env::var_os("VICTORY_PIPELINE_CACHE_DIR"));
    let setting = settings_dir.as_ref().and_then(|d| {
        xiaohu_hle::settings::layer_value(&d.join("settings.ini"), "pipeline_cache_dir")
    });
    add_pipeline_notes(
        &mut entries,
        &mut seen,
        &pipeline_dirs(
            env.as_deref(),
            setting.as_deref(),
            cfg.as_ref().map(|c| c.effective_cache_dir()),
            root,
        ),
    );

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let out_dir = if let Some(ref c) = cfg
        && c.logs_dir.is_dir()
    {
        c.logs_dir.clone()
    } else if root.join("logs").is_dir() {
        root.join("logs")
    } else {
        root.to_path_buf()
    };
    let zip_path = write_zip_unique(&out_dir, stamp, &entries)?;

    println!("{} bug-report log bundle:", xiaohu_core::version::brand());
    for (name, _) in &entries {
        println!("  included     {name}");
    }
    if entries.is_empty() {
        println!("  No Xiaohu log files found yet.");
    }
    let kb = fs::metadata(&zip_path)
        .map_or(0, |m| m.len())
        .div_ceil(1024);
    println!("Xiaohu logs zipped ({kb} KB): {}", zip_path.display());
    println!("Names, e-mail addresses and folders below your user folder are taken out. Look through the ZIP before sharing all the same.");
    Ok(())
}

#[cfg(test)]
mod zip_path_tests {
    use super::{
        MAX_CLASSIC_ZIP_ENTRIES, MAX_CLASSIC_ZIP32_FIELD, ensure_zip_entry_count, next_zip_path,
        validate_zip_sizes, write_zip, write_zip_unique, write_zip_unique_with,
    };

    /// The checked-arithmetic guard must not change a byte for valid inputs:
    /// two small Store entries, with the exact bytes the format prescribes
    /// (signatures, sizes, offsets 37 and 77, central dir of 102 bytes, EOCD).
    #[test]
    fn write_zip_bytes_match_the_store_format_for_valid_entries() {
        let dir = std::env::temp_dir().join(format!("xiaohu-zip-golden-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("golden.zip");
        let entries = vec![
            ("a.txt".to_owned(), b"hi".to_vec()),
            ("b.txt".to_owned(), b"there".to_vec()),
        ];
        write_zip(&dest, &entries).unwrap();
        let zip = std::fs::read(&dest).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();

        let local = |name: &[u8], data: &[u8]| -> Vec<u8> {
            let mut v = Vec::new();
            v.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
            v.extend_from_slice(&20u16.to_le_bytes()); // version needed
            v.extend_from_slice(&(1u16 << 11).to_le_bytes()); // UTF-8 names
            v.extend_from_slice(&0u16.to_le_bytes()); // method = Store
            v.extend_from_slice(&0u16.to_le_bytes()); // mod time
            v.extend_from_slice(&0u16.to_le_bytes()); // mod date
            v.extend_from_slice(&super::crc32(data).to_le_bytes());
            v.extend_from_slice(&(data.len() as u32).to_le_bytes());
            v.extend_from_slice(&(data.len() as u32).to_le_bytes());
            v.extend_from_slice(&(name.len() as u16).to_le_bytes());
            v.extend_from_slice(&0u16.to_le_bytes()); // extra len
            v.extend_from_slice(name);
            v
        };
        let central = |name: &[u8], data: &[u8], offset: u32| -> Vec<u8> {
            let mut v = Vec::new();
            v.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
            v.extend_from_slice(&20u16.to_le_bytes()); // version made by
            v.extend_from_slice(&20u16.to_le_bytes()); // version needed
            v.extend_from_slice(&(1u16 << 11).to_le_bytes()); // UTF-8 names
            v.extend_from_slice(&0u16.to_le_bytes()); // method = Store
            v.extend_from_slice(&0u16.to_le_bytes()); // mod time
            v.extend_from_slice(&0u16.to_le_bytes()); // mod date
            v.extend_from_slice(&super::crc32(data).to_le_bytes());
            v.extend_from_slice(&(data.len() as u32).to_le_bytes());
            v.extend_from_slice(&(data.len() as u32).to_le_bytes());
            v.extend_from_slice(&(name.len() as u16).to_le_bytes());
            v.extend_from_slice(&0u16.to_le_bytes()); // extra len
            v.extend_from_slice(&0u16.to_le_bytes()); // comment len
            v.extend_from_slice(&0u16.to_le_bytes()); // disk start
            v.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
            v.extend_from_slice(&0u32.to_le_bytes()); // external attrs
            v.extend_from_slice(&offset.to_le_bytes());
            v.extend_from_slice(name);
            v
        };
        let mut want = Vec::new();
        want.extend(local(b"a.txt", b"hi"));
        want.extend(b"hi"); // entry 1 starts at 0, ends at offset 37
        want.extend(local(b"b.txt", b"there"));
        want.extend(b"there"); // entry 2 starts at 37, ends at offset 77
        want.extend(central(b"a.txt", b"hi", 0));
        want.extend(central(b"b.txt", b"there", 37));
        want.extend_from_slice(&0x0605_4B50u32.to_le_bytes()); // EOCD
        want.extend_from_slice(&0u16.to_le_bytes()); // disk number
        want.extend_from_slice(&0u16.to_le_bytes()); // start disk
        want.extend_from_slice(&2u16.to_le_bytes()); // entries on disk
        want.extend_from_slice(&2u16.to_le_bytes()); // total entries
        want.extend_from_slice(&102u32.to_le_bytes()); // central dir size
        want.extend_from_slice(&77u32.to_le_bytes()); // central dir offset
        want.extend_from_slice(&0u16.to_le_bytes()); // comment len
        assert_eq!(zip, want, "the zip bytes for valid entries are unchanged");
    }

    /// Sizes that cannot be represented in a 32-bit zip are rejected, not
    /// silently truncated by the `as u32` casts they replace.
    #[test]
    fn oversized_entries_are_rejected_instead_of_truncated() {
        // A size past u32::MAX: rejected (pre-fix this truncated to 16).
        let huge: usize = (1usize << 32) + 16;
        let error = validate_zip_sizes(&[("big.log", huge)]).unwrap_err();
        assert!(error.to_string().contains("big.log"), "{error}");
        // The largest classic offset is one below the ZIP64 sentinel.
        let fits = MAX_CLASSIC_ZIP32_FIELD as usize - 30 - "max.log".len();
        assert!(validate_zip_sizes(&[("max.log", fits)]).is_ok());
        // An exact 0xFFFF_FFFF running offset is the ZIP64 sentinel.
        let sentinel = u32::MAX as usize - 30 - "max.log".len();
        assert!(validate_zip_sizes(&[("max.log", sentinel)]).is_err());
        assert!(validate_zip_sizes(&[("max.log", u32::MAX as usize)]).is_err());
    }

    /// The 16-bit name-length field (`name_bytes.len() as u16`) must not
    /// truncate: names longer than u16::MAX bytes are rejected.
    #[test]
    fn oversized_names_are_rejected_instead_of_truncated() {
        // u16::MAX bytes of 'a': the largest name that fits, ok.
        let max_name = "a".repeat(u16::MAX as usize);
        let max_data = MAX_CLASSIC_ZIP32_FIELD as usize - 30 - max_name.len();
        assert!(validate_zip_sizes(&[(&max_name, max_data)]).is_ok());
        let sentinel_data = u32::MAX as usize - 30 - max_name.len();
        assert!(validate_zip_sizes(&[(&max_name, sentinel_data)]).is_err());
        // One byte longer: the header's u16 name length would wrap to 0.
        let over_name = "a".repeat(u16::MAX as usize + 1);
        let error = validate_zip_sizes(&[(&over_name, 1)]).unwrap_err();
        assert!(error.to_string().contains("u16::MAX"), "{error}");
    }

    /// The EOCD value 0xFFFF is the ZIP64 sentinel; classic archives stop at
    /// 0xFFFE entries and larger counts are rejected instead of wrapped.
    #[test]
    fn too_many_entries_are_rejected_instead_of_truncated() {
        // 0xFFFE entries is the largest count that does not signal ZIP64.
        let max_entries: Vec<(&str, usize)> =
            (0..MAX_CLASSIC_ZIP_ENTRIES).map(|_| ("e", 0)).collect();
        assert_eq!(max_entries.len(), MAX_CLASSIC_ZIP_ENTRIES);
        assert!(validate_zip_sizes(&max_entries).is_ok());
        // One entry more is exactly 0xFFFF, the sentinel.
        let over_entries: Vec<(&str, usize)> =
            (0..=MAX_CLASSIC_ZIP_ENTRIES).map(|_| ("e", 0)).collect();
        let error = validate_zip_sizes(&over_entries).unwrap_err();
        assert!(error.to_string().contains("at most"), "{error}");
    }

    /// The all-ones 32-bit central-directory size is the ZIP64 sentinel, so
    /// classic archives must stay below it instead of truncating the size.
    #[test]
    fn oversized_central_directory_is_rejected_instead_of_truncated() {
        // The local-data offset stays below the ZIP32 limit, but the
        // central directory exceeds it; only the central check catches this.
        let big_name = "b".repeat(65_500);
        let entries: Vec<(&str, usize)> = vec![(&big_name, 0); MAX_CLASSIC_ZIP_ENTRIES];
        let error = validate_zip_sizes(&entries).unwrap_err();
        assert!(error.to_string().contains("central directory"), "{error}");
    }

    #[test]
    fn exact_zip64_central_directory_size_sentinel_is_rejected() {
        // With 65,534 entries, these names make the central directory exactly
        // 0xFFFF_FFFF bytes while the local-data offset remains below the limit.
        let base_name = "b".repeat(65_492);
        let first_name = "b".repeat(65_495);
        let mut entries: Vec<(&str, usize)> = vec![(&base_name, 0); MAX_CLASSIC_ZIP_ENTRIES];
        entries[0] = (&first_name, 0);
        let error = validate_zip_sizes(&entries).unwrap_err();
        assert!(error.to_string().contains("central directory"), "{error}");
    }

    #[test]
    fn the_entry_limit_is_the_classic_zip_limit() {
        assert!(ensure_zip_entry_count(MAX_CLASSIC_ZIP_ENTRIES).is_ok());
        let error = ensure_zip_entry_count(MAX_CLASSIC_ZIP_ENTRIES + 1).unwrap_err();
        assert!(error.to_string().contains("at most"), "{error}");
    }

    /// The writer that builds real bundles stops at the same limit: the last
    /// count that fits is written and reads back, one more is refused before
    /// anything is created.
    #[test]
    fn write_zip_writes_the_last_classic_count_and_refuses_the_sentinel() {
        let dir = std::env::temp_dir().join(format!("xiaohu-zip-count-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut entries: Vec<(String, Vec<u8>)> = (0..MAX_CLASSIC_ZIP_ENTRIES)
            .map(|i| (format!("{i}"), Vec::new()))
            .collect();
        let fits = dir.join("fits.zip");
        write_zip(&fits, &entries).unwrap();
        let bytes = std::fs::read(&fits).unwrap();
        let eocd = &bytes[bytes.len() - 22..];
        assert_eq!(&eocd[..4], &0x0605_4B50u32.to_le_bytes());
        let count = u16::from_le_bytes([eocd[10], eocd[11]]);
        assert_eq!(usize::from(count), MAX_CLASSIC_ZIP_ENTRIES);

        entries.push(("one-more".to_owned(), Vec::new()));
        let over = dir.join("over.zip");
        let error = write_zip(&over, &entries).unwrap_err();
        assert!(error.to_string().contains("at most"), "{error}");
        assert!(!over.exists(), "nothing is created for a refused archive");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn zip_path_uses_a_suffix_instead_of_replacing_an_existing_archive() {
        let dir = std::env::temp_dir().join(format!("xiaohu-zip-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let first = next_zip_path(&dir, 42);
        assert_eq!(first.file_name().unwrap(), "xiaohu-v3-logs-42.zip");
        std::fs::write(&first, b"keep this archive").unwrap();

        let second = next_zip_path(&dir, 42);
        assert_eq!(second.file_name().unwrap(), "xiaohu-v3-logs-42-1.zip");
        std::fs::write(&second, b"keep this archive too").unwrap();

        let third = next_zip_path(&dir, 42);
        assert_eq!(third.file_name().unwrap(), "xiaohu-v3-logs-42-2.zip");
        assert_eq!(std::fs::read(&first).unwrap(), b"keep this archive");
        assert_eq!(std::fs::read(&second).unwrap(), b"keep this archive too");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unique_writer_skips_names_claimed_before_it_starts() {
        let dir = std::env::temp_dir().join(format!("xiaohu-zip-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let first = dir.join("xiaohu-v3-logs-42.zip");
        let second = dir.join("xiaohu-v3-logs-42-1.zip");
        std::fs::write(&first, b"first").unwrap();
        std::fs::write(&second, b"second").unwrap();

        let path = write_zip_unique(&dir, 42, &[]).unwrap();
        assert_eq!(path.file_name().unwrap(), "xiaohu-v3-logs-42-2.zip");
        assert_eq!(std::fs::read(first).unwrap(), b"first");
        assert_eq!(std::fs::read(second).unwrap(), b"second");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unique_writer_retries_when_another_process_claims_the_name() {
        let dir = std::env::temp_dir().join(format!("xiaohu-zip-race-retry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut attempts = 0;
        let path = write_zip_unique_with(&dir, 42, &[], |dest, entries| {
            attempts += 1;
            if attempts == 1 {
                std::fs::write(dest, b"created by racing process").unwrap();
                return Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists).into());
            }
            write_zip(dest, entries)
        })
        .unwrap();

        assert_eq!(attempts, 2);
        assert_eq!(path.file_name().unwrap(), "xiaohu-v3-logs-42-1.zip");
        assert_eq!(
            std::fs::read(dir.join("xiaohu-v3-logs-42.zip")).unwrap(),
            b"created by racing process"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn write_zip_never_truncates_an_existing_archive() {
        let dir = std::env::temp_dir().join(format!("xiaohu-zip-create-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("existing.zip");
        std::fs::write(&dest, b"keep this archive").unwrap();

        assert!(write_zip(&dest, &[]).is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"keep this archive");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn unicode_entry_names_are_marked_as_utf8_in_both_headers() {
        let name = "logs/日本語.log";
        let dest = std::env::temp_dir().join(format!("xiaohu-zip-utf8-{}.zip", std::process::id()));
        let _ = std::fs::remove_file(&dest);
        super::write_zip(&dest, &[(name.to_owned(), Vec::new())]).unwrap();
        let zip = std::fs::read(&dest).unwrap();
        std::fs::remove_file(dest).unwrap();
        let central = 30 + name.len();
        for (flags, filename) in [(6, 30), (central + 8, central + 46)] {
            assert_ne!(u16::from_le_bytes([zip[flags], zip[flags + 1]]) & (1 << 11), 0);
            assert_eq!(&zip[filename..filename + name.len()], name.as_bytes());
        }
    }

    #[test]
    fn same_named_logs_keep_their_source_directories() {
        let root = std::env::temp_dir().join(format!("xiaohu-log-paths-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        for (dir, data) in [(&root, "root"), (&bin, "bin")] {
            std::fs::create_dir_all(dir.join("logs")).unwrap();
            std::fs::write(dir.join("logs/play.log"), data).unwrap();
        }
        let mut entries = Vec::new();
        let mut seen = std::collections::HashSet::new();
        super::add_logs(&mut entries, &mut seen, None, &root, &bin);
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(
            entries,
            [
                ("logs/play.log".into(), b"root".to_vec()),
                ("bin/logs/play.log".into(), b"bin".to_vec()),
            ]
        );
    }
}

#[cfg(test)]
mod contents_tests {
    use super::{PIPELINE_NOTES, add_data_files, add_logs, add_pipeline_notes, pipeline_dirs};
    use std::ffi::OsStr;
    use std::path::{Path, PathBuf};

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("xiaohu-zip-contents-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Diagnostics' text files in a logs folder go in beside the logs;
    /// an earlier zip and other files there do not.
    #[test]
    fn text_files_in_the_logs_folder_are_taken_with_the_logs() {
        let root = scratch("logs");
        let logs = root.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        for name in [
            "play.log", "stacks.TXT", "xiaohu-logs-1.zip", "frame.png", "my diary.txt", "othermod.log",
            "playlist.txt", "unrelated.log", "victory-nvidia-notes.log", "xiaohu-v3-20261225-120000-me.log",
        ] {
            std::fs::write(logs.join(name), name).unwrap();
        }
        let mut entries = Vec::new();
        let mut seen = std::collections::HashSet::new();
        add_logs(&mut entries, &mut seen, None, &root, &root.join("bin"));
        std::fs::remove_dir_all(&root).unwrap();
        let mut names: Vec<_> = entries.into_iter().map(|(name, _)| name).collect();
        names.sort();
        assert_eq!(names, ["logs/play.log", "logs/stacks.TXT"]);
    }

    /// After a stall, a lost card or a crash in the driver's compiler the notes
    /// on it are in the zip, redacted, from the folder in use first; saves and
    /// other files beside them are not.
    #[test]
    fn the_notes_on_stalls_lost_cards_and_compiler_crashes_are_taken() {
        let root = scratch("hangs");
        let (used, beside, pipelines) = (root.join("used"), root.join("beside"), root.join("pipelines"));
        for dir in [&used.join("00000000").join("saves"), &beside.join("7952987A"), &pipelines] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let private = r"no frame at C:\Users\Example Name\game";
        std::fs::write(used.join("stalls.log"), private).unwrap();
        std::fs::write(beside.join("stalls.log"), "not this one").unwrap();
        std::fs::write(beside.join("gpu-hang-seen.marker"), "count=1\n").unwrap();
        std::fs::write(beside.join("device-removed.marker"), "reason=0x887a0006\n").unwrap();
        std::fs::write(used.join("00000000").join("crashes.log"), private).unwrap();
        std::fs::write(used.join("00000000").join("saves").join("profile"), "a save").unwrap();
        std::fs::write(used.join("account.txt"), "not ours to send").unwrap();
        std::fs::create_dir_all(used.join("Example's copy")).unwrap();
        std::fs::write(used.join("Example's copy").join("crashes.log"), "not ours to send").unwrap();
        for name in ["compiling.txt", "compile-crashes.txt", "warm-bad.txt"] {
            std::fs::write(pipelines.join(name), private).unwrap();
        }
        let mut entries = Vec::new();
        let mut seen = std::collections::HashSet::new();
        add_data_files(&mut entries, &mut seen, &[used, beside, root.join("missing")]);
        add_pipeline_notes(&mut entries, &mut seen, &[pipelines]);
        std::fs::remove_dir_all(&root).unwrap();
        entries.sort();
        let clean = r"no frame at C:\Users\<user>\<path>";
        let expected = [
            ("cache/pipelines/compile-crashes.txt", clean),
            ("cache/pipelines/compiling.txt", clean),
            ("cache/pipelines/warm-bad.txt", clean),
            ("data/00000000/crashes.log", clean),
            ("data/device-removed.marker", "reason=0x887a0006\n"),
            ("data/gpu-hang-seen.marker", "count=1\n"),
            ("data/stalls.log", clean),
        ]
        .map(|(name, text)| (name.to_owned(), text.as_bytes().to_vec()));
        assert_eq!(entries, expected);
    }

    /// The folder in use comes first, and one named twice is looked in once.
    #[test]
    fn the_pipelines_folder_in_use_is_looked_in_first() {
        let root = Path::new("root");
        let env = |v: &'static str| Some(OsStr::new(v));
        assert_eq!(
            pipeline_dirs(env(" elsewhere "), None, Some(Path::new("cache")), root),
            [PathBuf::from("elsewhere"), Path::new("cache").join("pipelines"), root.join("cache").join("pipelines")]
        );
        assert_eq!(
            pipeline_dirs(env(""), None, Some(&root.join("cache")), root),
            [root.join("cache").join("pipelines")]
        );
        assert_eq!(
            pipeline_dirs(None, None, None, root),
            [root.join("cache").join("pipelines")]
        );
    }

    /// The folder `xiaohu run` keeps pipelines in comes first however it was
    /// named: a quoted variable (cmd keeps the quotes of
    /// `set XIAOHU_PIPELINE_CACHE_DIR="D:\my pso"`), or the settings file's
    /// `pipeline_cache_dir` when the variable is
    /// unset or blank; the variable wins over the file, `default` names none.
    #[test]
    fn the_pipelines_folder_is_the_one_run_uses() {
        let root = Path::new("root");
        let first = |env: Option<&str>, setting: Option<&str>| {
            pipeline_dirs(env.map(OsStr::new), setting, None, root).remove(0)
        };
        assert_eq!(first(Some("\"D:\\my pso\" "), None), PathBuf::from(r"D:\my pso"));
        assert_eq!(first(None, Some(r"E:\pso")), PathBuf::from(r"E:\pso"));
        assert_eq!(first(Some(" "), Some(r"E:\pso")), PathBuf::from(r"E:\pso"));
        assert_eq!(first(Some(r"D:\env"), Some(r"E:\pso")), PathBuf::from(r"D:\env"));
        assert_eq!(first(None, Some("default")), root.join("cache").join("pipelines"));
    }

    /// `static-samplers.txt` and the pipelines lists are taken from the
    /// first folder that has each, redacted like every text; the compiled
    /// pipelines beside them are not.
    #[test]
    fn the_notes_beside_the_pipelines_are_taken_and_nothing_else_there() {
        let root = scratch("notes");
        let (first, second) = (root.join("first"), root.join("second"));
        for dir in [&first, &second] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(second.join("static-samplers.txt"), "second").unwrap();
        std::fs::write(first.join("quad-pipelines.txt"), r"C:\Users\Example Name\x").unwrap();
        std::fs::write(second.join("quad-pipelines.txt"), "not this one").unwrap();
        std::fs::write(first.join("created-pipelines.bin"), [0u8; 8]).unwrap();
        let mut entries = Vec::new();
        let mut seen = std::collections::HashSet::new();
        add_pipeline_notes(&mut entries, &mut seen, &[first, second, root.join("missing")]);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(
            entries,
            [
                ("cache/pipelines/static-samplers.txt".to_owned(), b"second".to_vec()),
                ("cache/pipelines/quad-pipelines.txt".to_owned(), br"C:\Users\<user>\<path>".to_vec()),
            ]
        );
        assert!(PIPELINE_NOTES.contains(&"static-samplers.txt"));
    }
}

#[cfg(test)]
mod place_tests {
    use super::{add_text_file, controls_file, data_dirs};
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("xiaohu-zip-place-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn controls_file_follows_game_search_order_including_settings_dir() {
        let root = scratch("controls");
        let home = root.join("home");
        let bin = root.join("bin");
        let title = root.join("data").join("7952987A");
        let cwd = root.join("cwd");
        let data = root.join("user-data").join("7952987A");
        for dir in [&home, &bin, &title, &cwd, &data] {
            std::fs::create_dir_all(dir).unwrap();
        }
        assert_eq!(controls_file(None, None, &root, &bin, None, None), None);

        // The folder of the title's settings.ini comes after all other places.
        std::fs::write(data.join("controls.ini"), "e").unwrap();
        assert_eq!(
            controls_file(None, Some(&home), &root, &bin, Some(&cwd), Some(&data)),
            Some(data.join("controls.ini"))
        );

        // Working folder wins over settings_dir.
        std::fs::write(cwd.join("controls.ini"), "w").unwrap();
        assert_eq!(
            controls_file(None, Some(&home), &root, &bin, Some(&cwd), Some(&data)),
            Some(cwd.join("controls.ini"))
        );

        // bin wins over cwd and settings_dir.
        std::fs::write(bin.join("controls.ini"), "a").unwrap();
        assert_eq!(
            controls_file(None, Some(&home), &root, &bin, Some(&cwd), Some(&data)),
            Some(bin.join("controls.ini"))
        );

        // <root>\data\7952987A wins over bin.
        std::fs::write(title.join("controls.ini"), "b").unwrap();
        assert_eq!(
            controls_file(None, Some(&home), &root, &bin, Some(&cwd), Some(&data)),
            Some(title.join("controls.ini"))
        );

        // <root> wins over <root>\data\7952987A.
        std::fs::write(root.join("controls.ini"), "c").unwrap();
        assert_eq!(
            controls_file(None, Some(&home), &root, &bin, Some(&cwd), Some(&data)),
            Some(root.join("controls.ini"))
        );

        // <home> (where F1 -> Controls saves) wins over <root>.
        std::fs::write(home.join("controls.ini"), "h").unwrap();
        assert_eq!(
            controls_file(None, Some(&home), &root, &bin, Some(&cwd), Some(&data)),
            Some(home.join("controls.ini"))
        );

        // Explicit env path (trimmed) wins over everything.
        let elsewhere = root.join("mine.ini");
        std::fs::write(&elsewhere, "d").unwrap();
        let given = format!(" {} ", elsewhere.display());
        assert_eq!(
            controls_file(Some(&given), Some(&home), &root, &bin, Some(&cwd), Some(&data)),
            Some(elsewhere.clone())
        );

        // A missing explicit path falls through to the standard search order.
        let missing = root.join("missing.ini").display().to_string();
        assert_eq!(
            controls_file(Some(&missing), Some(&home), &root, &bin, Some(&cwd), Some(&data)),
            Some(home.join("controls.ini"))
        );

        // Removing higher-priority files falls back cleanly to cwd, then settings_dir.
        for p in [
            home.join("controls.ini"),
            root.join("controls.ini"),
            title.join("controls.ini"),
            bin.join("controls.ini"),
        ] {
            std::fs::remove_file(p).unwrap();
        }
        assert_eq!(
            controls_file(None, Some(&home), &root, &bin, None, Some(&data)),
            Some(data.join("controls.ini"))
        );
        assert_eq!(
            controls_file(None, Some(&home), &root, &bin, Some(&cwd), Some(&data)),
            Some(cwd.join("controls.ini"))
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn data_dirs_skips_portable_folder_when_override_env_is_set() {
        let root = Path::new("root");
        let configured = PathBuf::from("user-data");
        assert_eq!(
            data_dirs(Some(configured.clone()), true, root),
            vec![configured.clone()]
        );
        assert_eq!(
            data_dirs(Some(configured.clone()), false, root),
            vec![configured, root.join("data")]
        );
        assert_eq!(
            data_dirs(Some(root.join("data")), false, root),
            vec![root.join("data")]
        );
        assert_eq!(data_dirs(None, false, root), vec![root.join("data")]);
    }

    #[test]
    fn controls_ini_from_settings_dir_is_redacted_like_other_text_entries() {
        let root = scratch("controls-redact");
        let data = root.join("user-data").join("7952987A");
        std::fs::create_dir_all(&data).unwrap();
        let file = data.join("controls.ini");
        std::fs::write(&file, "# saved at C:\\Users\\Tester Name\\AppData\\Local\\victory\nsensitivity=1.5\n").unwrap();

        let found = controls_file(None, None, &root, &root.join("bin"), None, Some(&data)).unwrap();
        assert_eq!(found, file);
        let mut entries = Vec::new();
        let mut seen = HashSet::new();
        add_text_file(&mut entries, &mut seen, "controls.ini".to_owned(), &found);
        let _ = std::fs::remove_dir_all(&root);

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, "controls.ini");
        let text = String::from_utf8(entries[0].1.clone()).unwrap();
        assert!(!text.contains("Tester Name"), "username leaked: {text}");
        assert!(text.contains(r"C:\Users\<user>\<path>"));
        assert!(text.contains("sensitivity=1.5"));
    }
}

#[cfg(test)]
mod long_and_named_tests {
    use super::{TEXT_MOST, add_data_files, entry_name, read_text};
    use crate::privacy::{Mask, Whose};
    use std::io::{Seek, SeekFrom, Write};

    /// Every name in the zip can be unpacked on Windows, with the player's out
    /// of it, and what tells one log from another stays.
    #[test]
    fn a_name_in_the_zip_is_one_windows_takes() {
        let mask = |user: &str| Mask::new(&[(user.to_owned(), Whose::User)], &[]);
        let name = |user: &str, file: &str| {
            let (name, ending) = entry_name(file, &mask(user));
            name + &ending
        };
        assert_eq!(name("Jane", "victory-jane.txt"), "victory-user.txt");
        assert_eq!(name("Jane", "play.log.err"), "play.log.err");
        assert_eq!(name("Jane", "victory-nvidia-20261225-120000-401.log"), "victory-nvidia-20261225-120000-401.log");
        assert_eq!(name("Jane", "victory jane.doe@example.org.TXT"), "victory e-mail.TXT");
        // A player called as a part of our own names.
        for user in ["logs", "v3", "txt", "log", "xiaohu", "stack", "stall"] {
            for file in ["xiaohu-v3-20261225-120000-7.log", "stacks.txt", "stalls.log", "play.log"] {
                let got = name(user, file);
                assert!(!got.contains(['<', '>', ':', '"', '/', '\\', '|', '?', '*']), "{user}: {got}");
                assert_eq!(got.rsplit('.').next(), file.rsplit('.').next(), "{user}: {got}");
            }
        }
    }

    /// Of a file that is too long its beginning and its end are taken, whole
    /// lines only, and the text says so; `stalls.log` was left out before.
    #[test]
    fn a_very_long_log_gives_its_beginning_and_its_end_and_says_so() {
        let dir = std::env::temp_dir().join(format!("xiaohu-zip-long-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("stalls.log");
        let text: String = (0..1000).map(|i| format!("line {i} of C:\\Users\\Example Name\\x\n")).collect();
        let utf16: Vec<u8> = [0xFF, 0xFE].into_iter().chain(text.encode_utf16().flat_map(u16::to_le_bytes)).collect();
        for bytes in [text.clone().into_bytes(), utf16] {
            std::fs::write(&path, &bytes).unwrap();
            assert_eq!(read_text(&path, bytes.len() as u64, 400).unwrap(), text, "one that fits is whole");
            for most in 4000..4008 {
                let got = read_text(&path, most, 400).unwrap();
                assert!(got.len() < 5000, "{}", got.len());
                let (first, last) = got.split_once("[... left out here: ").expect("it says so");
                let last = last.split_once("...]\n").expect("a line of its own").1;
                assert!(first.starts_with("line 0 of ") && text.starts_with(first) && first.ends_with('\n'));
                assert!(last.starts_with("line ") && text.ends_with(last) && last.contains("line 999 of "));
            }
            // Nothing of a line that was cut in two.
            std::fs::write(&path, b"x".repeat(9000)).unwrap();
            assert!(!read_text(&path, 4000, 400).unwrap().contains('x'));
        }

        // Longer than the zip takes: in it, and masked. (One line of nothing fills the middle.)
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(b"first C:\\Users\\Example Name\\x\n").unwrap();
        file.seek(SeekFrom::Start(TEXT_MOST + 100)).unwrap();
        file.write_all(b"\nlast C:\\Users\\Example Name\\x\n").unwrap();
        drop(file);
        let mut entries = Vec::new();
        add_data_files(&mut entries, &mut std::collections::HashSet::new(), std::slice::from_ref(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, "data/stalls.log");
        let got = std::str::from_utf8(&entries[0].1).unwrap();
        assert!(got.starts_with("first C:\\Users\\<user>\\<path>\n[... left out here: "), "{got}");
        assert!(got.ends_with("...]\nlast C:\\Users\\<user>\\<path>\n"), "{got}");
    }
}

#[cfg(test)]
mod encoding_tests {
    use super::{add_text_file, decode_text};

    /// A play.log written as UTF-16 LE (with its byte order mark) goes into
    /// the zip, decoded, with the profile path in it redacted. It was left
    /// out before: `fs::read_to_string` refused it and nothing said so.
    #[test]
    fn a_utf16_play_log_is_included_and_redacted() {
        let user = "Example User";
        let text = format!(r"INFO mods: C:\Users\{user}\Xiaohu\bin\xiaohu.exe")
            + "\r\nERROR device removed\r\n";
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        let dir = std::env::temp_dir().join(format!("xiaohu-ziplogs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let path = dir.join("play.log");
        std::fs::write(&path, &bytes).expect("the log written");
        let mut entries = Vec::new();
        add_text_file(&mut entries, &mut std::collections::HashSet::new(), "logs/play.log".to_owned(), &path);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(entries.len(), 1, "the log is in the zip");
        let got = String::from_utf8(entries[0].1.clone()).expect("UTF-8 in the zip");
        assert_eq!(
            got,
            r"INFO mods: C:\Users\<user>\<path>".to_owned()
                + "\r\nERROR device removed\r\n"
        );
    }

    #[test]
    fn port2512_archive_scrubs_wide_profile_paths_and_skips_ambiguous_bytes() {
        let path = std::env::temp_dir().join(format!("ziplogs-wide-{}.log", std::process::id()));
        let text = r"C:\Users\Example User\play";
        let words = text.chars().map(u32::from);
        let le: Vec<_> = words.clone().flat_map(u32::to_le_bytes).collect();
        let be: Vec<_> = words.flat_map(u32::to_be_bytes).collect();
        for (bom, body) in [([255,254,0,0], &le), ([0,0,254,255], &be)] {
            std::fs::write(&path, [bom.as_slice(), body].concat()).unwrap();
            let mut entries = Vec::new();
            add_text_file(&mut entries, &mut Default::default(), "log".into(), &path);
            assert_eq!(entries[0].1.as_slice(), br"C:\Users\<user>\<path>");
        }
        std::fs::write(&path, le).unwrap();
        let mut entries = Vec::new();
        add_text_file(&mut entries, &mut Default::default(), "log".into(), &path);
        assert!(entries.is_empty());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn every_encoding_decodes() {
        let be: Vec<u8> = [0xFE, 0xFF]
            .into_iter()
            .chain("é ok".encode_utf16().flat_map(u16::to_be_bytes))
            .collect();
        assert_eq!(decode_text(&be), "é ok", "UTF-16 BE");
        // Cut off after an odd byte, and a lone surrogate: each a U+FFFD.
        assert_eq!(
            decode_text(&[0xFF, 0xFE, b'o', 0, b'k', 0, b'!']),
            "ok\u{FFFD}"
        );
        assert_eq!(decode_text(&[0xFF, 0xFE, 0x00, 0xD8, b'a', 0]), "\u{FFFD}a");
        assert_eq!(
            decode_text(b"\xEF\xBB\xBFkey = 1"),
            "key = 1",
            "UTF-8 without its mark"
        );
        assert_eq!(decode_text("plain é".as_bytes()), "plain é");
        // A code-page byte (0xE9, é in Windows-1252) is replaced, the rest kept.
        assert_eq!(
            decode_text(b"caf\xE9 crash at +0x19f4f58"),
            "caf\u{FFFD} crash at +0x19f4f58"
        );
    }
}
