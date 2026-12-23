//! Cross-fork Xbox game save importer (`victory.exe import-save`).
//!
//! Accepts either a folder (another install root, `data`, `<title_id>`, `saves`,
//! `<XUID>`, `<SCID>`, or a folder containing `xgamesave` containers) or a `.zip`
//! archive. Auto-discovers Xbox `xgamesave` containers (`<name>~<16hex>` with a
//! committed `v<N>/manifest`), rejects wrong-title saves and self-imports, remaps
//! foreign XUID folders to Xiaohu's local XUID (`0009000000000001`), skips
//! incompatible foreign `storage/` files, preserves existing
//! `SettingsProfileSettings*` containers, and automatically backs up any existing
//! saves into `<data_dir>/<title_id>/save-backups/saves-backup-<timestamp>.zip`
//! before atomically swapping the imported saves into place.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use xiaohu_hle::settings::save_share;

/// Default Xbox title ID (`7952987A`).
pub const DEFAULT_TITLE_ID: &str = save_share::DEFAULT_TITLE_ID;

const SAVES: &str = "saves";
const BACKUPS: &str = "save-backups";
const SETTINGS_PREFIX: &str = "SettingsProfileSettings";

/// Canonical 16-hex XUID directory name for Xiaohu's local user (`xuser::XUID`).
fn target_user() -> String {
    format!("{:016X}", xiaohu_hle::modules::xuser::XUID)
}

/// Canonical Xbox service configuration ID folder name for `title_id`.
fn target_scid(title_id: &str) -> String {
    save_share::scid_for_title(title_id)
}

/// Reason a save import was refused or failed.
#[derive(Debug, PartialEq, Eq)]
pub enum ImportError {
    /// Invalid `--title-id` argument (must be 8 hex digits).
    InvalidTitleId(String),
    /// No compatible save for this title was found at the given path.
    NoSave,
    /// Found saves belonging to a different Xbox title.
    OtherTitle(String),
    /// Multiple foreign player XUID folders exist and none matches Xiaohu's XUID.
    ManyPlayers,
    /// User selected a single save container instead of the parent folder holding all containers.
    OneContainer,
    /// Selected file is not a `.zip` archive.
    NotAZip,
    /// Source resolves inside the destination title directory (self-import).
    SelfImport,
    /// Filesystem, archive, or atomic swap failure.
    Failed(String),
}

impl ImportError {
    pub fn message(&self) -> String {
        match self {
            ImportError::InvalidTitleId(id) => {
                format!("Invalid title ID {id:?} (expected 8 hexadecimal characters, e.g. {DEFAULT_TITLE_ID}).")
            }
            ImportError::NoSave => {
                "No compatible save for this title was found at that location. Select an install folder, its data/title/saves/XUID/SCID folder, or an exported .zip archive.".to_owned()
            }
            ImportError::OtherTitle(other) => {
                format!("Refused: the saves at that location belong to another title ({other}).")
            }
            ImportError::ManyPlayers => {
                "Refused: multiple player XUID folders were found. Select the specific player XUID folder inside saves/.".to_owned()
            }
            ImportError::OneContainer => {
                "Refused: that is a single save container. Select its parent folder so all save containers are imported together.".to_owned()
            }
            ImportError::NotAZip => {
                "Refused: select a folder or a .zip save archive.".to_owned()
            }
            ImportError::SelfImport => {
                "Refused: source and destination refer to the same Xiaohu save directory.".to_owned()
            }
            ImportError::Failed(why) => {
                format!("Save import failed: {why}. Your existing saves were left untouched.")
            }
        }
    }
}

impl From<io::Error> for ImportError {
    fn from(e: io::Error) -> Self {
        ImportError::Failed(e.to_string())
    }
}

/// Discovered save source before staging.
#[derive(Debug, PartialEq, Eq)]
pub enum Source {
    /// A `.zip` archive containing save files.
    Zip(PathBuf),
    /// A directory containing `xgamesave` container folders (`<name>~<16hex>`).
    Containers(PathBuf),
}

/// Details of a completed save import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportReport {
    /// Number of save containers imported (for folder imports; `None` for zip imports).
    pub containers: Option<usize>,
    /// Number of save files written.
    pub files: usize,
    /// Total bytes written across all imported save files.
    pub bytes: u64,
    /// Automatic backup `.zip` created from prior saves, or `None` if there were no prior saves.
    pub backup: Option<PathBuf>,
    /// Destination `saves` directory where the imported saves were placed.
    pub destination: PathBuf,
}

fn is_hex(text: &str, len: usize) -> bool {
    text.len() == len && text.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_scid(name: &str) -> bool {
    let mut segs = name.split('-');
    matches!(
        (
            segs.next(),
            segs.next(),
            segs.next(),
            segs.next(),
            segs.next(),
            segs.next()
        ),
        (Some(a), Some(b), Some(c), Some(d), Some(e), None)
            if is_hex(a, 8)
                && is_hex(b, 4)
                && is_hex(c, 4)
                && is_hex(d, 4)
                && is_hex(e, 12)
    )
}

fn is_other_scid(name: &str, title_id: &str) -> bool {
    is_scid(name) && !name.eq_ignore_ascii_case(&target_scid(title_id))
}

fn is_container_name(name: &str) -> bool {
    name.split_once('~')
        .is_some_and(|(kind, id)| !kind.is_empty() && is_hex(id, 16))
}

fn list_dirs(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut found: Vec<(String, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| Some((e.file_name().into_string().ok()?, e.path())))
        .collect();
    found.sort();
    found
}

fn find_child_dir_ci(dir: &Path, want: &str) -> Option<PathBuf> {
    list_dirs(dir)
        .into_iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(want))
        .map(|(_, path)| path)
}

/// True if `dir` holds at least one committed `xgamesave` version (`v<N>/manifest`).
fn has_committed_version(dir: &Path) -> bool {
    list_dirs(dir).iter().any(|(name, path)| {
        name.strip_prefix('v')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            && path.join("manifest").is_file()
    })
}

/// All committed `xgamesave` container subdirectories inside `dir`.
fn discover_containers(dir: &Path) -> Vec<(String, PathBuf)> {
    list_dirs(dir)
        .into_iter()
        .filter(|(name, path)| is_container_name(name) && has_committed_version(path))
        .collect()
}

/// Finds our title's SCID container folder inside a `<XUID>` directory.
fn find_in_user_dir(dir: &Path, title_id: &str) -> Result<PathBuf, ImportError> {
    let scid = target_scid(title_id);
    let titles: Vec<(String, PathBuf)> = list_dirs(dir)
        .into_iter()
        .filter(|(_, path)| !discover_containers(path).is_empty())
        .collect();
    if let Some((_, path)) = titles.iter().find(|(name, _)| name.eq_ignore_ascii_case(&scid)) {
        return Ok(path.clone());
    }
    Err(titles
        .first()
        .map_or(ImportError::NoSave, |(name, _)| ImportError::OtherTitle(name.clone())))
}

/// Finds our title's container folder inside a `saves/` directory, preferring our XUID
/// or accepting a single foreign XUID directory (to be remapped on import).
fn find_in_saves_dir(dir: &Path, title_id: &str) -> Result<PathBuf, ImportError> {
    let user = target_user();
    let players: Vec<(String, PathBuf)> = list_dirs(dir)
        .into_iter()
        .filter(|(name, _)| is_hex(name, 16))
        .collect();
    if let Some((_, path)) = players.iter().find(|(name, _)| name.eq_ignore_ascii_case(&user)) {
        return find_in_user_dir(path, title_id);
    }
    match players.as_slice() {
        [] => Err(ImportError::NoSave),
        [(_, path)] => find_in_user_dir(path, title_id),
        _ => Err(ImportError::ManyPlayers),
    }
}

/// Auto-discovers a save source from `picked` (a `.zip` file, or a folder at any level:
/// fork/install root, `data`, `<title_id>`, `saves`, `<XUID>`, `<SCID>`, or containers folder).
pub fn find_source(picked: &Path, title_id: &str) -> Result<Source, ImportError> {
    let title_id = normalize_title_id(title_id)?;
    if picked.is_file() {
        let is_zip = picked
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"));
        return if is_zip {
            Ok(Source::Zip(picked.to_path_buf()))
        } else {
            Err(ImportError::NotAZip)
        };
    }
    if !picked.is_dir() {
        return Err(ImportError::NoSave);
    }

    let name = picked
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if is_container_name(&name) && has_committed_version(picked) {
        return Err(ImportError::OneContainer);
    }
    if !discover_containers(picked).is_empty() {
        return if is_other_scid(&name, &title_id) {
            Err(ImportError::OtherTitle(name))
        } else {
            Ok(Source::Containers(picked.to_path_buf()))
        };
    }

    let children = list_dirs(picked);
    if children.iter().any(|(_, path)| !discover_containers(path).is_empty()) {
        return find_in_user_dir(picked, &title_id).map(Source::Containers);
    }
    if children.iter().any(|(child_name, path)| {
        is_hex(child_name, 16)
            && list_dirs(path)
                .iter()
                .any(|(_, title_path)| !discover_containers(title_path).is_empty())
    }) {
        return find_in_saves_dir(picked, &title_id).map(Source::Containers);
    }

    // Check `<picked>/saves`, `<picked>/<title_id>/saves`, and `<picked>/data/<title_id>/saves`.
    if let Some(saves) = find_child_dir_ci(picked, SAVES) {
        return find_in_saves_dir(&saves, &title_id).map(Source::Containers);
    }
    if let Some(title_sub) = find_child_dir_ci(picked, &title_id)
        && let Some(saves) = find_child_dir_ci(&title_sub, SAVES)
    {
        return find_in_saves_dir(&saves, &title_id).map(Source::Containers);
    }
    if let Some(data_sub) = find_child_dir_ci(picked, "data")
        && let Some(title_sub) = find_child_dir_ci(&data_sub, &title_id)
        && let Some(saves) = find_child_dir_ci(&title_sub, SAVES)
    {
        return find_in_saves_dir(&saves, &title_id).map(Source::Containers);
    }

    // Report a clear wrong-title error if another 8-hex title folder has saves here.
    let mut search_roots = vec![picked.to_path_buf()];
    if let Some(data_sub) = find_child_dir_ci(picked, "data") {
        search_roots.push(data_sub);
    }
    let other_title = search_roots
        .iter()
        .flat_map(|base| list_dirs(base))
        .find(|(child_name, path)| {
            is_hex(child_name, 8)
                && !child_name.eq_ignore_ascii_case(&title_id)
                && find_child_dir_ci(path, SAVES).is_some()
        })
        .map(|(child_name, _)| child_name);

    Err(other_title.map_or(ImportError::NoSave, ImportError::OtherTitle))
}

fn normalize_title_id(raw: &str) -> Result<String, ImportError> {
    let trimmed = raw.trim();
    if is_hex(trimmed, 8) {
        Ok(trimmed.to_ascii_uppercase())
    } else {
        Err(ImportError::InvalidTitleId(raw.to_owned()))
    }
}

fn is_within(path: &Path, dir: &Path) -> bool {
    match (std::fs::canonicalize(path), std::fs::canonicalize(dir)) {
        (Ok(p), Ok(d)) => p.starts_with(d),
        _ => false,
    }
}

fn copy_dir_counted(from: &Path, to: &Path) -> io::Result<(usize, u64)> {
    std::fs::create_dir_all(to)?;
    let mut files = 0usize;
    let mut bytes = 0u64;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        let ft = entry.file_type()?;
        if ft.is_dir() {
            let (f, b) = copy_dir_counted(&entry.path(), &target)?;
            files += f;
            bytes += b;
        } else if ft.is_file() {
            let copied = std::fs::copy(entry.path(), &target)?;
            files += 1;
            bytes += copied;
        }
    }
    Ok((files, bytes))
}

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new_in(parent: &Path) -> io::Result<Self> {
        let pid = std::process::id();
        for n in 0..1000u32 {
            let dir = parent.join(format!(".save-import-{pid}-{n}"));
            match std::fs::create_dir(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not create temporary import staging folder",
        ))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Extracts the 16-hex XUID segment (if any) immediately preceding `scid` in a raw zip entry path.
fn raw_entry_xuid(raw_name: &str, scid: &str) -> Option<String> {
    let parts: Vec<&str> = raw_name
        .split(['/', '\\'])
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    parts.windows(2).find_map(|w| {
        (is_hex(w[0], 16) && w[1].eq_ignore_ascii_case(scid)).then(|| w[0].to_ascii_uppercase())
    })
}

/// Extracts a foreign SCID (if any) from a raw zip entry path.
fn raw_entry_other_scid(raw_name: &str, title_id: &str) -> Option<String> {
    raw_name
        .split(['/', '\\'])
        .find(|&p| is_other_scid(p, title_id))
        .map(str::to_owned)
}

/// Imports saves from `source` (folder or `.zip`) into `<data_dir>/<title_id>/saves`.
pub fn import_save(
    data_dir: &Path,
    title_id: &str,
    source: &Path,
) -> Result<ImportReport, ImportError> {
    let title_id = normalize_title_id(title_id)?;
    let discovered = find_source(source, &title_id)?;
    let title_dir = data_dir.join(&title_id);
    let backups_dir = title_dir.join(BACKUPS);
    let user = target_user();
    let scid = target_scid(&title_id);

    match discovered {
        Source::Containers(from) => {
            // Reject importing from the live `saves/` directory into itself, while
            // allowing players to restore automatic backup folders under
            // `<title_dir>/save-backups/`.
            if is_within(&from, &title_dir.join(SAVES)) {
                return Err(ImportError::SelfImport);
            }
            let taken: Vec<(String, PathBuf)> = discover_containers(&from)
                .into_iter()
                .filter(|(name, _)| !name.starts_with(SETTINGS_PREFIX))
                .collect();
            if taken.is_empty() {
                return Err(ImportError::NoSave);
            }

            std::fs::create_dir_all(&title_dir)?;
            let scratch = ScratchDir::new_in(&title_dir)?;
            let staged = scratch.path().join("staged");
            let dest_scid = staged.join(SAVES).join(&user).join(&scid);
            let mut total_files = 0usize;
            let mut total_bytes = 0u64;
            for (name, path) in &taken {
                let (f, b) = copy_dir_counted(path, &dest_scid.join(name))?;
                total_files += f;
                total_bytes += b;
            }

            let applied = save_share::apply_staged_dir(
                &title_dir,
                &staged,
                Some(&backups_dir),
                true,
            )
            .map_err(ImportError::Failed)?
            .ok_or_else(|| ImportError::Failed("staged save directory was empty".to_owned()))?;

            Ok(ImportReport {
                containers: Some(taken.len()),
                files: total_files,
                bytes: total_bytes,
                backup: applied.backup,
                destination: title_dir.join(SAVES),
            })
        }
        Source::Zip(zip_path) => {
            let zip_bytes = std::fs::read(&zip_path)?;
            let raw_entries = save_share::read_zip_bytes(&zip_bytes)
                .map_err(|e| ImportError::Failed(format!("invalid zip archive: {e}")))?;

            // Detect distinct XUIDs targeting our title inside the zip so multi-player
            // archives never merge two players' saves together.
            let mut xuids = BTreeSet::new();
            let mut other_title: Option<String> = None;
            for (name, _) in &raw_entries {
                if let Some(xuid) = raw_entry_xuid(name, &scid) {
                    xuids.insert(xuid);
                }
                if other_title.is_none() {
                    other_title = raw_entry_other_scid(name, &title_id);
                }
            }
            let only_our_xuid = if xuids.len() > 1 {
                if xuids.contains(&user) {
                    true
                } else {
                    return Err(ImportError::ManyPlayers);
                }
            } else {
                false
            };

            let mut normalized: Vec<(PathBuf, Vec<u8>)> = Vec::new();
            for (raw_name, data) in raw_entries {
                if only_our_xuid
                    && let Some(xuid) = raw_entry_xuid(&raw_name, &scid)
                    && xuid != user
                {
                    continue;
                }
                let Some(rel) = save_share::normalize_save_entry_for_title(&raw_name, &title_id)
                else {
                    continue;
                };
                // Skip incompatible foreign `storage/` files; import only `saves/`.
                let is_saves = rel
                    .components()
                    .next()
                    .and_then(|c| c.as_os_str().to_str())
                    .is_some_and(|s| s.eq_ignore_ascii_case(SAVES));
                if !is_saves {
                    continue;
                }
                normalized.push((rel, data));
            }

            if normalized.is_empty() {
                return Err(other_title.map_or(ImportError::NoSave, ImportError::OtherTitle));
            }

            std::fs::create_dir_all(&title_dir)?;
            let scratch = ScratchDir::new_in(&title_dir)?;
            let staged = scratch.path().join("staged");
            let mut total_files = 0usize;
            let mut total_bytes = 0u64;
            for (rel, data) in &normalized {
                let dst = staged.join(rel);
                if let Some(parent) = dst.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&dst, data)?;
                total_files += 1;
                total_bytes += data.len() as u64;
            }

            let applied = save_share::apply_staged_dir(
                &title_dir,
                &staged,
                Some(&backups_dir),
                true,
            )
            .map_err(ImportError::Failed)?
            .ok_or_else(|| ImportError::Failed("staged zip save directory was empty".to_owned()))?;

            Ok(ImportReport {
                containers: None,
                files: total_files,
                bytes: total_bytes,
                backup: applied.backup,
                destination: title_dir.join(SAVES),
            })
        }
    }
}

/// CLI entry point for `victory.exe import-save <path> [--data-dir <dir>] [--title-id <id>]`.
pub fn run(source: &Path, data_dir: Option<&Path>, title_id: &str) -> Result<()> {
    let resolved_data = match data_dir {
        Some(dir) => dir.to_path_buf(),
        None => xiaohu_core::Config::load()?.data_dir,
    };
    match import_save(&resolved_data, title_id, source) {
        Ok(report) => {
            let mb = report.bytes as f64 / 1_000_000.0;
            match report.containers {
                Some(count) => println!(
                    "Save imported: {count} container(s), {} file(s) ({mb:.2} MB) -> {}",
                    report.files,
                    report.destination.display()
                ),
                None => println!(
                    "Save imported from zip: {} file(s) ({mb:.2} MB) -> {}",
                    report.files,
                    report.destination.display()
                ),
            }
            match report.backup {
                Some(backup) => println!("Backup saved : {}", backup.display()),
                None => println!("Backup saved : none (no prior saves existed)"),
            }
            println!("Game settings: existing SettingsProfileSettings preserved.");
            Ok(())
        }
        Err(err) => bail!("{}", err.message()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "xiaohu-save-import-{label}-{}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write_file(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn read_file(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap_or_else(|e| format!("({e})"))
    }

    fn make_container(scid_dir: &Path, name: &str, version: u32, payload: &str) {
        write_file(
            &scid_dir.join(name).join(format!("v{version}")).join("manifest"),
            "manifest-data",
        );
        write_file(
            &scid_dir.join(name).join(format!("v{version}")).join("0"),
            payload,
        );
    }

    fn make_foreign_install(root: &Path, xuid: &str, payload: &str) -> PathBuf {
        let title_dir = root.join("data").join(DEFAULT_TITLE_ID);
        let scid_dir = title_dir
            .join(SAVES)
            .join(xuid)
            .join(target_scid(DEFAULT_TITLE_ID));
        make_container(&scid_dir, "Player~333dc56ddffd8ea0", 4, payload);
        make_container(&scid_dir, "SARC0015~f3ad35e1a05a7da0", 1, payload);
        make_container(
            &scid_dir,
            "SettingsProfileSettings~0b4e25fca06268d0",
            1,
            "foreign settings",
        );
        write_file(
            &title_dir.join("storage").join("settings.xml"),
            "foreign storage",
        );
        scid_dir
    }

    #[test]
    fn discovers_saves_from_all_supported_folder_levels() {
        let root = TempDir::new("discover");
        let scid_dir = make_foreign_install(root.path(), &target_user(), "slot-a");
        let title_dir = root.path().join("data").join(DEFAULT_TITLE_ID);
        let user_dir = title_dir.join(SAVES).join(target_user());

        for candidate in [
            root.path().to_path_buf(),
            root.path().join("data"),
            title_dir.clone(),
            title_dir.join(SAVES),
            user_dir,
            scid_dir.clone(),
        ] {
            assert_eq!(
                find_source(&candidate, DEFAULT_TITLE_ID),
                Ok(Source::Containers(scid_dir.clone())),
                "failed for {}",
                candidate.display()
            );
        }

        // Arbitrarily named containers folder also works.
        let custom_dir = root.path().join("exported-containers");
        make_container(&custom_dir, "Player~333dc56ddffd8ea0", 2, "flat");
        assert_eq!(
            find_source(&custom_dir, DEFAULT_TITLE_ID),
            Ok(Source::Containers(custom_dir))
        );

        // Single container, storage dir, missing path, non-zip file, and zip file.
        assert_eq!(
            find_source(&scid_dir.join("Player~333dc56ddffd8ea0"), DEFAULT_TITLE_ID),
            Err(ImportError::OneContainer)
        );
        assert_eq!(
            find_source(&title_dir.join("storage"), DEFAULT_TITLE_ID),
            Err(ImportError::NoSave)
        );
        assert_eq!(
            find_source(&root.path().join("does-not-exist"), DEFAULT_TITLE_ID),
            Err(ImportError::NoSave)
        );
        write_file(&root.path().join("notes.txt"), "hi");
        assert_eq!(
            find_source(&root.path().join("notes.txt"), DEFAULT_TITLE_ID),
            Err(ImportError::NotAZip)
        );
        write_file(&root.path().join("save.ZIP"), "zip-placeholder");
        assert_eq!(
            find_source(&root.path().join("save.ZIP"), DEFAULT_TITLE_ID),
            Ok(Source::Zip(root.path().join("save.ZIP")))
        );
    }

    #[test]
    fn rejects_wrong_title_and_uncommitted_containers() {
        let root = TempDir::new("wrong-title");
        let other_scid = "00000000-0000-0000-0000-000012345678";
        let other_dir = root
            .path()
            .join("data")
            .join("12345678")
            .join(SAVES)
            .join(target_user())
            .join(other_scid);
        make_container(&other_dir, "Player~333dc56ddffd8ea0", 1, "other");

        assert_eq!(
            find_source(root.path(), DEFAULT_TITLE_ID),
            Err(ImportError::OtherTitle("12345678".to_owned()))
        );
        assert_eq!(
            find_source(&root.path().join("data"), DEFAULT_TITLE_ID),
            Err(ImportError::OtherTitle("12345678".to_owned()))
        );
        assert_eq!(
            find_source(other_dir.parent().unwrap(), DEFAULT_TITLE_ID),
            Err(ImportError::OtherTitle(other_scid.to_owned()))
        );
        assert_eq!(
            find_source(&other_dir, DEFAULT_TITLE_ID),
            Err(ImportError::OtherTitle(other_scid.to_owned()))
        );

        let uncommitted = TempDir::new("uncommitted");
        std::fs::create_dir_all(
            uncommitted
                .path()
                .join("Player~333dc56ddffd8ea0")
                .join("v1.new"),
        )
        .unwrap();
        assert_eq!(
            find_source(uncommitted.path(), DEFAULT_TITLE_ID),
            Err(ImportError::NoSave)
        );
    }

    #[test]
    fn remaps_foreign_xuid_preserves_settings_skips_storage_and_creates_backup_zip() {
        let dest_home = TempDir::new("dest");
        let src_home = TempDir::new("src");
        let data_dir = dest_home.path().join("data");
        let title_dir = data_dir.join(DEFAULT_TITLE_ID);
        let scid = target_scid(DEFAULT_TITLE_ID);
        let our_scid_dir = title_dir.join(SAVES).join(target_user()).join(&scid);

        // Existing Xiaohu save, extra container, player settings, and storage.
        make_container(&our_scid_dir, "Player~333dc56ddffd8ea0", 12, "my progress");
        make_container(&our_scid_dir, "SARC0000~f3a9b4e1a0576c96", 1, "my old slot");
        make_container(
            &our_scid_dir,
            "SettingsProfileSettings~0b4e25fca06268d0",
            4,
            "my settings",
        );
        write_file(&title_dir.join("storage").join("mine.dat"), "my storage");

        // Foreign fork install using a different XUID (`0009000000000ABC`).
        let foreign_scid = make_foreign_install(src_home.path(), "0009000000000ABC", "their progress");

        let report = import_save(&data_dir, DEFAULT_TITLE_ID, src_home.path()).unwrap();
        assert_eq!(report.containers, Some(2));
        assert_eq!(report.files, 4);
        assert_eq!(
            read_file(&our_scid_dir.join("Player~333dc56ddffd8ea0/v4/0")),
            "their progress"
        );
        assert_eq!(
            read_file(&our_scid_dir.join("SARC0015~f3ad35e1a05a7da0/v1/0")),
            "their progress"
        );
        assert!(
            !our_scid_dir.join("Player~333dc56ddffd8ea0/v12").exists(),
            "old version must not be mixed with imported version"
        );
        assert!(
            !our_scid_dir.join("SARC0000~f3a9b4e1a0576c96").exists(),
            "old containers must be replaced whole"
        );
        assert_eq!(
            read_file(&our_scid_dir.join("SettingsProfileSettings~0b4e25fca06268d0/v4/0")),
            "my settings",
            "existing SettingsProfileSettings must be preserved"
        );
        assert_eq!(
            read_file(&title_dir.join("storage").join("mine.dat")),
            "my storage",
            "existing storage must stay intact"
        );
        assert!(
            !title_dir.join("storage").join("settings.xml").exists(),
            "incompatible foreign storage must be skipped"
        );
        assert!(
            !title_dir.join(SAVES).join("0009000000000ABC").exists(),
            "foreign XUID must be remapped to 0009000000000001"
        );
        assert_eq!(
            read_file(&foreign_scid.join("Player~333dc56ddffd8ea0/v4/0")),
            "their progress",
            "source directory must remain untouched"
        );

        let backup = report.backup.expect("expected automatic backup zip");
        assert!(backup.starts_with(title_dir.join(BACKUPS)));
        let backup_name = backup.file_name().unwrap().to_str().unwrap();
        assert!(
            backup_name.starts_with("saves-backup-") && backup_name.ends_with(".zip"),
            "unexpected backup filename: {backup_name}"
        );

        // Restoring from the backup zip brings back the original saves while keeping settings.
        let restored = import_save(&data_dir, DEFAULT_TITLE_ID, &backup).unwrap();
        assert_eq!(restored.containers, None);
        assert_eq!(
            read_file(&our_scid_dir.join("Player~333dc56ddffd8ea0/v12/0")),
            "my progress"
        );
        assert_eq!(
            read_file(&our_scid_dir.join("SARC0000~f3a9b4e1a0576c96/v1/0")),
            "my old slot"
        );
        assert_eq!(
            read_file(&our_scid_dir.join("SettingsProfileSettings~0b4e25fca06268d0/v4/0")),
            "my settings"
        );
    }

    #[test]
    fn rejects_self_import_and_handles_first_import_without_backup() {
        let dest_home = TempDir::new("self-dest");
        let src_home = TempDir::new("self-src");
        let data_dir = dest_home.path().join("data");
        let title_dir = data_dir.join(DEFAULT_TITLE_ID);
        let scid = target_scid(DEFAULT_TITLE_ID);

        make_foreign_install(src_home.path(), &target_user(), "first import");
        let report = import_save(&data_dir, DEFAULT_TITLE_ID, &src_home.path().join("data")).unwrap();
        assert_eq!(report.backup, None, "first import has no prior save to back up");
        assert_eq!(report.containers, Some(2));

        let our_scid_dir = title_dir.join(SAVES).join(target_user()).join(&scid);
        for own in [
            dest_home.path().to_path_buf(),
            data_dir.clone(),
            title_dir.clone(),
            title_dir.join(SAVES),
            title_dir.join(SAVES).join(target_user()),
            our_scid_dir.clone(),
        ] {
            assert_eq!(
                import_save(&data_dir, DEFAULT_TITLE_ID, &own),
                Err(ImportError::SelfImport),
                "expected self-import rejection for {}",
                own.display()
            );
        }
    }

    #[test]
    fn restores_pre_start_and_zero_id_backup_folders_inside_save_backups() {
        let dest_home = TempDir::new("restore-backup-dir");
        let data_dir = dest_home.path().join("data");
        let title_dir = data_dir.join(DEFAULT_TITLE_ID);
        let scid = target_scid(DEFAULT_TITLE_ID);
        let our_scid_dir = title_dir.join(SAVES).join(target_user()).join(&scid);

        // Live save + player settings.
        make_container(&our_scid_dir, "Player~333dc56ddffd8ea0", 9, "current broken progress");
        make_container(
            &our_scid_dir,
            "SettingsProfileSettings~0b4e25fca06268d0",
            3,
            "my live settings",
        );

        // Automatic pre-start backup folder inside `<title_dir>/save-backups/`.
        let auto_backup = title_dir.join(BACKUPS).join("saves-20261222-120000");
        let auto_scid = auto_backup.join(SAVES).join(target_user()).join(&scid);
        make_container(&auto_scid, "Player~333dc56ddffd8ea0", 5, "auto backup progress");
        make_container(
            &auto_scid,
            "SettingsProfileSettings~0b4e25fca06268d0",
            1,
            "old settings",
        );

        let report = import_save(&data_dir, DEFAULT_TITLE_ID, &auto_backup).unwrap();
        assert_eq!(report.containers, Some(1));
        assert!(report.backup.is_some());
        assert_eq!(
            read_file(&our_scid_dir.join("Player~333dc56ddffd8ea0/v5/0")),
            "auto backup progress"
        );
        assert_eq!(
            read_file(&our_scid_dir.join("SettingsProfileSettings~0b4e25fca06268d0/v3/0")),
            "my live settings",
            "live settings must survive backup folder restore"
        );

        // Zero-ID recovery backup folder inside `<title_dir>/save-backups/` (with our SCID).
        let zero_backup = title_dir
            .join(BACKUPS)
            .join("zero-id-recovery-20261222-120001");
        let zero_scid = zero_backup.join(SAVES).join(target_user()).join(&scid);
        make_container(&zero_scid, "Player~333dc56ddffd8ea0", 2, "zero recovery progress");

        let report2 = import_save(&data_dir, DEFAULT_TITLE_ID, &zero_backup).unwrap();
        assert_eq!(report2.containers, Some(1));
        assert_eq!(
            read_file(&our_scid_dir.join("Player~333dc56ddffd8ea0/v2/0")),
            "zero recovery progress"
        );
    }

    #[test]
    fn imports_zip_with_foreign_xuid_and_skips_foreign_storage() {
        let dest_home = TempDir::new("zip-dest");
        let src_home = TempDir::new("zip-src");
        let data_dir = dest_home.path().join("data");
        let title_dir = data_dir.join(DEFAULT_TITLE_ID);
        let scid = target_scid(DEFAULT_TITLE_ID);
        let our_scid_dir = title_dir.join(SAVES).join(target_user()).join(&scid);

        make_container(
            &our_scid_dir,
            "SettingsProfileSettings~0b4e25fca06268d0",
            2,
            "keep my settings",
        );

        let zip_path = src_home.path().join("foreign-save.zip");
        let entries = vec![
            (
                format!("saves/0009000000000DEF/{scid}/Player~333dc56ddffd8ea0/v7/manifest"),
                b"m".to_vec(),
            ),
            (
                format!("saves/0009000000000DEF/{scid}/Player~333dc56ddffd8ea0/v7/0"),
                b"zip progress".to_vec(),
            ),
            (
                format!(
                    "saves/0009000000000DEF/{scid}/SettingsProfileSettings~0b4e25fca06268d0/v1/0"
                ),
                b"foreign zip settings".to_vec(),
            ),
            ("storage/incompatible.bin".to_owned(), b"skip me".to_vec()),
        ];
        save_share::write_zip_file(&zip_path, &entries).unwrap();

        let report = import_save(&data_dir, DEFAULT_TITLE_ID, &zip_path).unwrap();
        assert_eq!(report.files, 2);
        assert_eq!(
            read_file(&our_scid_dir.join("Player~333dc56ddffd8ea0/v7/0")),
            "zip progress"
        );
        assert_eq!(
            read_file(&our_scid_dir.join("SettingsProfileSettings~0b4e25fca06268d0/v2/0")),
            "keep my settings"
        );
        assert!(!title_dir.join("storage").exists());
        assert!(!title_dir.join(SAVES).join("0009000000000DEF").exists());
    }
}
