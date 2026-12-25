//! `xiaohu zip-logs`: bundles the latest Xiaohu logs and settings into a
//! single `.zip` with the user's own profile path and common profile paths
//! redacted in text entries.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

/// Classic ZIP reserves the all-ones count as the ZIP64 sentinel.
const MAX_CLASSIC_ZIP_ENTRIES: usize = u16::MAX as usize - 1;
/// Classic ZIP reserves the all-ones 32-bit size/offset as the ZIP64 sentinel.
const MAX_CLASSIC_ZIP32_FIELD: u64 = u32::MAX as u64 - 1;

// Wine's Windows user can differ from the host account. Match the profile
// directory itself, including mixed separators and escaped log paths.
fn sanitize_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut copied = 0;
    let sep = ['/', '\\'];
    for (i, _) in input.match_indices(sep) {
        if i < copied {
            continue;
        }
        // Only absolute paths. Leave ordinary asset folders like data/users/ intact.
        if input[..i]
            .ends_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '\\'))
        {
            continue;
        }
        if input[i..].starts_with("//")
            && (input[..i].ends_with("http:") || input[..i].ends_with("https:"))
        {
            continue;
        }
        let path = input[i..].trim_start_matches(sep);
        let Some(end) = path.find(sep) else { continue };
        let root = &path[..end];
        if !root.eq_ignore_ascii_case("Users") && !root.eq_ignore_ascii_case("home") {
            continue;
        }
        let rest = path[end..].trim_start_matches(sep);
        let user = rest
            .split(['/', '\\', '"', '\r', '\n', '\t', '\0'])
            .next()
            .unwrap_or_default();
        // Preserve a trailing diagnostic. A space alone can be part of the name.
        let user = user.split_once(": ").map_or(user, |(name, _)| name);
        if user.is_empty() || matches!(user, "." | ".." | "<user>") {
            continue;
        }
        let start = input.len() - rest.len();
        out.push_str(&input[copied..start]);
        out.push_str("<user>");
        copied = start + user.len();
    }
    out.push_str(&input[copied..]);
    out
}

#[cfg(test)]
mod redaction_tests {
    use super::{add_text_file, sanitize_text};
    use std::collections::HashSet;

    #[test]
    fn masks_profile_components_without_relying_on_the_process_username() {
        for (input, expected) in [
            (r"D:\uSeRs\Example Name\logs", r"D:\uSeRs\<user>\logs"),
            (r"C:/Users/Tést-user\cache", r"C:/Users/<user>\cache"),
            (r"Z:\home\host-user\game", r"Z:\home\<user>\game"),
            (
                r#"{"path":"C:\\Users\\Example\\file"}"#,
                r#"{"path":"C:\\Users\\<user>\\file"}"#,
            ),
            (
                "a=/home/x/a b=/home/y/b",
                "a=/home/<user>/a b=/home/<user>/b",
            ),
            ("\"/home/Example Name\"\r\nnext", "\"/home/<user>\"\r\nnext"),
        ] {
            assert_eq!(sanitize_text(input), expected);
            assert_eq!(sanitize_text(expected), expected);
        }
    }

    #[test]
    fn preserves_unrelated_diagnostics() {
        assert_eq!(
            sanitize_text(r"C:\Users\Example Name: access denied"),
            r"C:\Users\<user>: access denied"
        );
        assert_eq!(
            sanitize_text("https://users/example/log"),
            "https://users/example/log"
        );
        let input = r"data/users/mesh /home/../lib D:\UsersBackup\file C:\Users\";
        assert_eq!(sanitize_text(input), input);
    }

    #[test]
    fn text_log_entry_masks_windows_username_in_path() {
        let dir = std::env::temp_dir().join(format!("xiaohu-zip-redact-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("play.log");
        std::fs::write(
            &log,
            "INFO start: C:\\Users\\Tester Name\\AppData\\Local\\victory\\logs\\xiaohu.log\r\n",
        )
        .unwrap();

        let mut entries = Vec::new();
        let mut seen = HashSet::new();
        add_text_file(&mut entries, &mut seen, "logs/play.log".to_owned(), &log);
        std::fs::remove_dir_all(&dir).unwrap();

        assert_eq!(entries.len(), 1);
        let content = String::from_utf8(entries[0].1.clone()).unwrap();
        assert!(!content.contains("Tester Name"), "username leaked: {content}");
        assert!(
            content.contains(r"C:\Users\<user>\AppData\Local\victory\logs\xiaohu.log"),
            "unexpected redacted output: {content}"
        );
    }
}

/// The components of a profile folder's path (`D:\Profiles\Alice` gives
/// `D:`, `Profiles`, `Alice`), for [`redact_profile`]; `None` for a path
/// with no folder above its last component, where there is nothing to tell
/// the profile's name from any other word.
fn profile_components(profile: &str) -> Option<Vec<&str>> {
    let parts: Vec<&str> = profile
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .collect();
    (parts.len() >= 2).then_some(parts)
}

/// Where `component` ends in `text` if `text` starts with it, compared
/// without regard to case.
fn component_end(text: &str, component: &str) -> Option<usize> {
    let mut rest = text.char_indices();
    let mut end = 0;
    for wanted in component.chars() {
        let (at, found) = rest.next()?;
        if !found.to_lowercase().eq(wanted.to_lowercase()) {
            return None;
        }
        end = at + found.len_utf8();
    }
    Some(end)
}

/// Whether a path component can end where `rest` begins: at the end of the
/// text, at a separator, or at a character that closes a path in a log
/// line. A letter, a digit or another character of a name means a longer
/// name that only starts alike (`Alice2`, `Alice.bak`), which is not the
/// profile's.
fn ends_component(rest: &str) -> bool {
    let mut chars = rest.chars();
    match chars.next() {
        None => true,
        Some('.') => chars.next().is_none_or(char::is_whitespace),
        Some(c) => {
            c.is_whitespace()
                || matches!(
                    c,
                    '/' | '\\'
                        | '"'
                        | '\''
                        | '\0'
                        | ':'
                        | ','
                        | ';'
                        | ')'
                        | ']'
                        | '}'
                        | '<'
                        | '>'
                        | '|'
                        | '?'
                        | '*'
                )
        }
    }
}

/// `input` with the last component of the user's own profile folder
/// replaced by `<user>` wherever the folder's whole path is written:
/// in any case, with either separator, and with separators doubled as an
/// escaped path has them. [`sanitize_text`] knows a profile by the folder
/// above it (`Users`, `home`); this one knows the folder Windows gives
/// (`USERPROFILE`), which can be anywhere (`D:\Profiles\Alice`) and need not
/// be named as the account is.
fn redact_profile(input: &str, profile: &str) -> String {
    let Some(parts) = profile_components(profile) else {
        return input.to_owned();
    };
    let sep = ['/', '\\'];
    let mut out = String::with_capacity(input.len());
    let mut copied = 0;
    for (start, _) in input.char_indices() {
        if start < copied {
            continue;
        }
        // Not in the middle of a longer word (`XD:\Profiles\Alice`).
        if input[..start].ends_with(char::is_alphanumeric) {
            continue;
        }
        let mut at = start;
        let mut name = start;
        let mut matched = true;
        for (i, part) in parts.iter().enumerate() {
            if i > 0 {
                let after = input[at..].trim_start_matches(sep);
                if after.len() == input.len() - at {
                    matched = false;
                    break;
                }
                at = input.len() - after.len();
            }
            name = at;
            match component_end(&input[at..], part) {
                Some(len) => at += len,
                None => {
                    matched = false;
                    break;
                }
            }
        }
        if matched && ends_component(&input[at..]) {
            out.push_str(&input[copied..name]);
            out.push_str("<user>");
            copied = at;
        }
    }
    out.push_str(&input[copied..]);
    out
}

/// The user's profile folder as Windows gives it (`USERPROFILE`), read once.
fn own_profile() -> Option<&'static str> {
    static PROFILE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    PROFILE
        .get_or_init(|| std::env::var("USERPROFILE").ok().filter(|p| !p.trim().is_empty()))
        .as_deref()
}

/// Every redaction of a text entry: the user's own profile folder by its
/// exact path ([`redact_profile`]), then profile folders by where they
/// lie ([`sanitize_text`]).
fn redact(input: &str, profile: Option<&str>) -> String {
    let clean = match profile {
        Some(profile) => sanitize_text(&redact_profile(input, profile)),
        None => sanitize_text(input),
    };
    // Older loader errors include the installation path, even outside a profile.
    const PREFIX: &str = "Error: preparing ";
    if !clean.contains(PREFIX) {
        return clean;
    }
    let mut out = String::with_capacity(clean.len());
    for line in clean.split_inclusive('\n') {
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
    out
}

#[test]
fn legacy_prepare_error_keeps_only_the_dll_leaf() {
    let path = std::env::temp_dir().join("sample.dll");
    let log = format!("Error: preparing {}: malformed image\r\n", path.display());
    assert_eq!(redact(&log, None), "Error: preparing <path> sample.dll: malformed image\r\n");
}

#[cfg(test)]
mod profile_redaction_tests {
    use super::{redact, redact_profile};

    #[test]
    fn a_profile_outside_users_is_redacted_by_its_exact_path() {
        // No `Users` or `home` above it, and not named as the account is:
        // only the path Windows gives finds it.
        let profile = r"D:\Profiles\Alice";
        for (input, expected) in [
            (
                r"cache D:\Profiles\Alice\AppData\Local\victory",
                r"cache D:\Profiles\<user>\AppData\Local\victory",
            ),
            (r"d:/profiles/ALICE/x", r"d:/profiles/<user>/x"),
            (
                r#"{"path":"D:\\Profiles\\Alice\\file"}"#,
                r#"{"path":"D:\\Profiles\\<user>\\file"}"#,
            ),
            (
                "folder=D:\\Profiles\\Alice\r\nnext",
                "folder=D:\\Profiles\\<user>\r\nnext",
            ),
            (
                r"D:\Profiles\Alice: access denied",
                r"D:\Profiles\<user>: access denied",
            ),
            (r"D:\Profiles\Alice", r"D:\Profiles\<user>"),
            (
                r"a D:\Profiles\Alice\x b D:/Profiles/Alice/y",
                r"a D:\Profiles\<user>\x b D:/Profiles/<user>/y",
            ),
            (r"left D:\Profiles\Alice.", r"left D:\Profiles\<user>."),
        ] {
            assert_eq!(redact_profile(input, profile), expected);
            // What is redacted stays as it is.
            assert_eq!(redact_profile(expected, profile), expected);
            assert_eq!(redact(input, Some(profile)), expected);
        }
    }

    #[test]
    fn a_longer_name_that_starts_alike_is_left_alone() {
        let profile = r"D:\Profiles\Alice";
        for input in [
            r"D:\Profiles\Alice2\file",
            r"D:\Profiles\Alice.bak\file",
            r"D:\Profiles\Alice_old",
            r"D:\Profiles\Alicia\file",
            r"XD:\Profiles\Alice\file",
            r"D:\Profiles2\Alice\file",
            r"D:\Profiles",
            r"Alice opened D:\Profiles",
            "",
        ] {
            assert_eq!(redact_profile(input, profile), input, "{input}");
        }
    }

    #[test]
    fn short_and_unicode_names_and_other_drives_are_redacted() {
        assert_eq!(redact_profile(r"E:\P\A\log", r"E:\P\A"), r"E:\P\<user>\log");
        assert_eq!(redact_profile(r"E:\P\AB\log", r"E:\P\A"), r"E:\P\AB\log");
        assert_eq!(
            redact_profile(r"x:\хранилище\ЖЕНЯ\play.log", r"X:\Хранилище\Женя"),
            r"x:\хранилище\<user>\play.log"
        );
        assert_eq!(
            redact_profile(r"\\server\share\Tést-user\cache", r"\\server\share\Tést-user"),
            r"\\server\share\<user>\cache"
        );
    }

    #[test]
    fn a_profile_with_no_folder_above_it_redacts_nothing() {
        for profile in ["", "Alice", r"D:\", "/"] {
            assert_eq!(
                redact_profile(r"D:\ Alice D:\Alice", profile),
                r"D:\ Alice D:\Alice"
            );
        }
    }

    #[test]
    fn the_exact_path_and_the_common_folders_are_both_redacted() {
        // The account's name differs from its folder's, and a second
        // profile is named on the same line.
        let line = r"C:\Users\Bob\x and D:\Profiles\Alice\y";
        assert_eq!(
            redact(line, Some(r"D:\Profiles\Alice")),
            r"C:\Users\<user>\x and D:\Profiles\<user>\y"
        );
        // Without a profile folder to go by, the common folders still are.
        assert_eq!(
            redact(line, None),
            r"C:\Users\<user>\x and D:\Profiles\Alice\y"
        );
        // A profile under `Users` is redacted once, not twice.
        assert_eq!(
            redact(r"C:\Users\Alice\x", Some(r"C:\Users\Alice")),
            r"C:\Users\<user>\x"
        );
    }

    #[test]
    fn realistic_log_lines_mask_profile_paths_across_formats() {
        // 1. Standard C:\Users\<name> profile with realistic runtime log lines.
        let std_profile = r"C:\Users\Alice";
        for (input, expected) in [
            // key=value fields (unquoted)
            (
                r"2026-12-07T21:21:47Z INFO xiaohu_hle::modules::dstorage::store: dstorage store: read dir=C:\Users\Alice\AppData\Local\victory\cache\dstorage entries=11892",
                r"2026-12-07T21:21:47Z INFO xiaohu_hle::modules::dstorage::store: dstorage store: read dir=C:\Users\<user>\AppData\Local\victory\cache\dstorage entries=11892",
            ),
            (
                r"2026-12-07T21:21:47Z INFO xiaohu_loader::windows: image mapped base=0x7ffb74b00000 path=C:\Users\Alice\AppData\Local\victory\cache\images\xiaohu-image-1234.dll",
                r"2026-12-07T21:21:47Z INFO xiaohu_loader::windows: image mapped base=0x7ffb74b00000 path=C:\Users\<user>\AppData\Local\victory\cache\images\xiaohu-image-1234.dll",
            ),
            // Game folder under the profile, quoted (single and double)
            (
                r#"# console=series-x switches: VICTORY_MENU_ARGS=play 'C:\Users\Alice\Games\MyTitle\game_scarlett_master.exe' --res '1440'"#,
                r#"# console=series-x switches: VICTORY_MENU_ARGS=play 'C:\Users\<user>\Games\MyTitle\game_scarlett_master.exe' --res '1440'"#,
            ),
            (
                r#"INFO victory: loaded path="C:\Users\Alice\Desktop\MyTitle\victory-settings.txt" entries=7"#,
                r#"INFO victory: loaded path="C:\Users\<user>\Desktop\MyTitle\victory-settings.txt" entries=7"#,
            ),
            // Forward, backward, and mixed slashes + extended-length prefix (profile in the middle)
            (
                r"INFO victory: cache=c:/users/ALICE/AppData/Local/victory/shaders mix=C:/Users/Alice\AppData\Local/victory",
                r"INFO victory: cache=c:/users/<user>/AppData/Local/victory/shaders mix=C:/Users/<user>\AppData\Local/victory",
            ),
            (
                r"INFO victory: open path=\\?\C:\Users\Alice\AppData\Local\victory\logs\xiaohu.log uri=file:///C:/Users/Alice/AppData/Local/victory",
                r"INFO victory: open path=\\?\C:\Users\<user>\AppData\Local\victory\logs\xiaohu.log uri=file:///C:/Users/<user>/AppData/Local/victory",
            ),
            // Short 8.3 form under C:\Users\ is masked by sanitize_text
            (
                r"INFO victory: temp=C:\Users\ALICES~1\AppData\Local\Temp\xiaohu.tmp",
                r"INFO victory: temp=C:\Users\<user>\AppData\Local\Temp\xiaohu.tmp",
            ),
        ] {
            let masked = redact(input, Some(std_profile));
            assert_eq!(masked, expected);
            assert!(!masked.contains("Alice"), "name leaked in: {masked}");
            assert!(!masked.contains("ALICES~1"), "short name leaked in: {masked}");
        }

        // 2. Profile outside C:\Users with a space in the name.
        let space_profile = r"D:\Profiles\Jane Doe";
        for (input, expected) in [
            (
                r"dir=D:\Profiles\Jane Doe\AppData\Local\victory\cache\dstorage entries=42",
                r"dir=D:\Profiles\<user>\AppData\Local\victory\cache\dstorage entries=42",
            ),
            (
                r#"exe="D:\Profiles\Jane Doe\Games\MyTitle\game_scarlett_master.exe""#,
                r#"exe="D:\Profiles\<user>\Games\MyTitle\game_scarlett_master.exe""#,
            ),
            (
                r"path=d:/profiles/jane doe/Desktop/Title/game.exe",
                r"path=d:/profiles/<user>/Desktop/Title/game.exe",
            ),
            (
                r"open=\\?\D:\Profiles\Jane Doe\AppData\Local\victory\logs\xiaohu.log",
                r"open=\\?\D:\Profiles\<user>\AppData\Local\victory\logs\xiaohu.log",
            ),
            (
                r"dir=C:\Users\Jane Doe\AppData\Local\victory\logs\xiaohu.log",
                r"dir=C:\Users\<user>\AppData\Local\victory\logs\xiaohu.log",
            ),
        ] {
            let masked = redact(input, Some(space_profile));
            assert_eq!(masked, expected);
            assert!(!masked.to_lowercase().contains("jane doe"), "space name leaked: {masked}");
        }

        // 3. Profile with non-ASCII letters (both under Users and outside Users, case-folded).
        let unicode_profile = r"D:\Profiles\Mária Kováč";
        for (input, expected) in [
            (
                r"dir=D:\Profiles\Mária Kováč\AppData\Local\victory\cache",
                r"dir=D:\Profiles\<user>\AppData\Local\victory\cache",
            ),
            (
                r"dir=d:/profiles/mária kováč/Games/Title/game.exe",
                r"dir=d:/profiles/<user>/Games/Title/game.exe",
            ),
            (
                r#"path="C:\Users\Mária Kováč\AppData\Local\victory\logs\xiaohu.log""#,
                r#"path="C:\Users\<user>\AppData\Local\victory\logs\xiaohu.log""#,
            ),
        ] {
            let masked = redact(input, Some(unicode_profile));
            assert_eq!(masked, expected);
            assert!(
                !masked.to_lowercase().contains("mária"),
                "non-ASCII name leaked: {masked}"
            );
        }

        // 4. Documented limits that intentionally or currently slip through:
        // - 8.3 short form outside Users/home (no GetShortPathNameW lookup)
        // - NT device / WSL prefix immediately before Users (alphanumeric before separator)
        // - bare username outside a profile path
        let short_custom = r"temp=D:\Profiles\JANEDO~1\AppData\Local\Temp\x.tmp";
        assert_eq!(redact(short_custom, Some(space_profile)), short_custom);
        let nt_device = r"path=\Device\HarddiskVolume3\Users\Alice\AppData\Local\victory";
        assert_eq!(redact(nt_device, Some(std_profile)), nt_device);
        let bare = "account=Alice game=E:\\Alice\\Title\\game.exe";
        assert_eq!(redact(bare, Some(std_profile)), bare);
    }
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

fn add_text_file(
    entries: &mut Vec<(String, Vec<u8>)>,
    seen: &mut HashSet<String>,
    zip_name: String,
    path: &Path,
) {
    if !seen.insert(zip_name.to_ascii_lowercase()) {
        return;
    }
    if let Ok(bytes) = fs::read(path) {
        let text = decode_text(&bytes);
        if text.contains('\0') {
            return; // Unrecognized wide or binary content cannot be reliably redacted.
        }
        let clean = redact(&text, own_profile());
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

/// Whether a file in a logs folder goes into the zip: the logs, text files
/// diagnostics leave there (`*.txt`), and a launcher's separate stderr
/// sidecar (`play.log.err`).
fn is_log_text(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name.eq_ignore_ascii_case("play.log.err"))
        || path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("log") || e.eq_ignore_ascii_case("txt"))
}

/// The text files the layer keeps beside its compiled pipelines, which a
/// report on pipelines compiled again or drawn wrong needs and which are in
/// no logs folder: the static samplers' order (Wine) and the pipelines
/// lists.
const PIPELINE_NOTES: [&str; 3] = [
    "static-samplers.txt",
    "quad-pipelines.txt",
    "drawn-pipelines.txt",
];
/// The largest of them taken: they are lists of names, a few hundred KB.
const PIPELINE_NOTE_MAX: u64 = 8 << 20;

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
        if let Some(path) = found
            && fs::metadata(&path).is_ok_and(|m| m.len() <= PIPELINE_NOTE_MAX)
        {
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
                    add_text_file(entries, seen, format!("{prefix}/{name}"), &p);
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

    // 3. data\*\crashes.log & settings.ini (from Xiaohu/Victory data_dir, plus portable data\)
    for data_dir in data_dirs(configured, env_set, root) {
        if let Ok(rd) = fs::read_dir(&data_dir) {
            for ent in rd.flatten() {
                let sub = ent.path();
                if sub.is_dir() {
                    let title_id = sub.file_name().unwrap_or_default().to_string_lossy();
                    for fname in ["crashes.log", "settings.ini"] {
                        let p = sub.join(fname);
                        if p.is_file() {
                            add_file(format!("data/{title_id}/{fname}"), &p);
                        }
                    }
                }
            }
        }
    }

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
    println!("Review the ZIP before sharing. File names and other personal information may remain.");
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
    use super::{PIPELINE_NOTES, add_logs, add_pipeline_notes, pipeline_dirs};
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
        for name in ["play.log", "stacks.TXT", "xiaohu-logs-1.zip", "frame.png"] {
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
                ("cache/pipelines/quad-pipelines.txt".to_owned(), br"C:\Users\<user>\x".to_vec()),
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
        assert!(text.contains(r"C:\Users\<user>\AppData\Local\victory"));
        assert!(text.contains("sensitivity=1.5"));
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
            r"INFO mods: C:\Users\<user>\Xiaohu\bin\xiaohu.exe".to_owned()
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
            assert_eq!(entries[0].1.as_slice(), br"C:\Users\<user>\play");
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
