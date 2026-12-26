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

use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use xiaohu_core::host_files::{copy_writable, remove_dir_all};
use xiaohu_hle::playthroughs;
use xiaohu_hle::settings::save_share;

/// Default Xbox title ID (`7952987A`).
pub const DEFAULT_TITLE_ID: &str = save_share::DEFAULT_TITLE_ID;

const SAVES: &str = "saves";
const BACKUPS: &str = "save-backups";
/// The folder in which an early version kept the saves of players whose manifest names no title ID.
const ZERO_TITLE_ID: &str = "00000000";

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
    /// The archive holds the same save in several folders.
    ManySets,
    /// User selected a single save container instead of the parent folder holding all containers.
    OneContainer,
    /// Selected file is not a `.zip` archive.
    NotAZip,
    /// Source resolves inside the destination title directory (self-import).
    SelfImport,
    /// A game runs on the destination, or another import does.
    GameRunning,
    /// The player's saves are still in `00000000`: the game would not show an import made here.
    PlaysOnZeroId,
    /// Nobody can say which playthrough it would go into.
    Playthrough(String),
    /// The folder has the saves of several playthroughs, but not of the chosen one.
    OtherPlaythrough,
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
            ImportError::ManySets => {
                "Refused: the same save is in several folders of that archive (old backups?). Select the one folder, or a .zip of it, that holds the saves you want.".to_owned()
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
            ImportError::GameRunning => {
                "Refused: the game is running and may save at any moment (or another import is not through yet). Close the game, then import again.".to_owned()
            }
            ImportError::PlaysOnZeroId => xiaohu_core::i18n::text("saves.import_on_zero_id").to_owned(),
            ImportError::Playthrough(why) => {
                format!("Refused: the chosen playthrough cannot be used ({why}). Choose one in the launcher, then import again.")
            }
            ImportError::OtherPlaythrough => {
                "Refused: that folder holds several playthroughs, but not the one chosen now. Choose the playthrough it belongs to first, or select the one saves folder in it that you want.".to_owned()
            }
            ImportError::Failed(why) if why.contains(save_share::RECOVERY_AT) => {
                format!("Save import failed: {why}. The saves from before the import are in that folder.")
            }
            ImportError::Failed(why) => {
                format!("Save import failed: {why}. Your existing saves were left untouched.")
            }
        }
    }
}

impl From<save_share::NothingToImport> for ImportError {
    fn from(why: save_share::NothingToImport) -> Self {
        use save_share::NothingToImport as Why;
        match why {
            Why::NoSave => ImportError::NoSave,
            Why::OtherTitle(other) => ImportError::OtherTitle(other),
            Why::ManyPlayers => ImportError::ManyPlayers,
            Why::ManySets => ImportError::ManySets,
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
    /// What became of the player's own saves; empty when there is nothing to say.
    pub own_saves: String,
    /// Where an import is now that was staged in the F1 menu and still waited:
    /// this one came after it, and the next start does not apply it any more.
    pub set_aside: Option<PathBuf>,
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
    is_scid(name)
        && !name.eq_ignore_ascii_case(&target_scid(title_id))
        && !save_share::is_zero_scid(name)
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

/// Every container folder in `dir` but the settings, also one with no save in it:
/// the set is then not all there was, and the player's own save of that name stays.
/// Fails for one that is a link or has one in it: its content would be missing.
fn containers_to_import(dir: &Path) -> io::Result<Vec<(String, PathBuf)>> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else { continue };
        if !is_container_name(&name) || save_share::is_settings(&name) {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            return Err(save_share::link_refused(&entry.path()));
        }
        if kind.is_dir() {
            save_share::refuse_links(&entry.path())?;
            found.push((name, entry.path()));
        }
    }
    found.sort();
    Ok(found)
}

/// Finds our title's SCID container folder inside a `<XUID>` directory.
fn find_in_user_dir(dir: &Path, title_id: &str) -> Result<PathBuf, ImportError> {
    let scid = target_scid(title_id);
    let titles: Vec<(String, PathBuf)> = list_dirs(dir)
        .into_iter()
        .filter(|(_, path)| !discover_containers(path).is_empty())
        .collect();
    let ours = titles.iter().find(|(name, _)| name.eq_ignore_ascii_case(&scid));
    if let Some((_, path)) = ours.or_else(|| titles.iter().find(|(name, _)| save_share::is_zero_scid(name))) {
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

    if let Some(saves) = find_child_dir_ci(picked, SAVES) {
        return find_in_saves_dir(&saves, &title_id).map(Source::Containers);
    }
    // `<picked>/<title_id>/saves`, `<picked>/data/<title_id>/saves`, and only without a save
    // in them those of `00000000`: an early version kept the saves of this title there.
    let data_sub = find_child_dir_ci(picked, "data");
    let roots: Vec<PathBuf> = std::iter::once(picked.to_path_buf()).chain(data_sub).collect();
    let mut has_our_folder = false;
    for id in [title_id.as_str(), ZERO_TITLE_ID] {
        for root in &roots {
            let Some(saves) = find_child_dir_ci(root, id).and_then(|dir| find_child_dir_ci(&dir, SAVES)) else {
                continue;
            };
            has_our_folder = true;
            match find_in_saves_dir(&saves, &title_id) {
                Err(ImportError::NoSave) => {}
                found => return found.map(Source::Containers),
            }
        }
    }
    if has_our_folder {
        return Err(ImportError::NoSave);
    }

    // Report a clear wrong-title error if another 8-hex title folder has saves here.
    let other_title = roots
        .iter()
        .flat_map(|base| list_dirs(base))
        .find(|(child_name, path)| is_hex(child_name, 8) && find_child_dir_ci(path, SAVES).is_some())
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
            let copied = copy_writable(&entry.path(), &target)?;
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
        let _ = remove_dir_all(&self.0);
    }
}

/// [`import_save`] for a player, whose game is in `title_dir` if that is known.
/// Refused while the game would not show the saves imported here.
pub fn import_for_player(
    data_dir: &Path,
    title_dir: Option<&Path>,
    title_id: &str,
    source: &Path,
) -> Result<ImportReport, ImportError> {
    let id = normalize_title_id(title_id)?;
    let id = u32::from_str_radix(&id, 16).map_err(|_| ImportError::InvalidTitleId(title_id.to_owned()))?;
    if crate::run::import_would_go_unseen(data_dir, title_dir, id) {
        return Err(ImportError::PlaysOnZeroId);
    }
    import_save(data_dir, title_id, source)
}

/// Imports saves from `source` (folder or `.zip`) into `<data_dir>/<title_id>/saves`.
pub fn import_save(
    data_dir: &Path,
    title_id: &str,
    source: &Path,
) -> Result<ImportReport, ImportError> {
    import_save_when(playthroughs::enabled(), data_dir, title_id, source)
}

/// [`import_save`], into the playthrough the next start plays when `grouped`.
fn import_save_when(
    grouped: bool,
    data_dir: &Path,
    title_id: &str,
    source: &Path,
) -> Result<ImportReport, ImportError> {
    let title_id = normalize_title_id(title_id)?;
    let playthrough = playthroughs::chosen_when(grouped, data_dir, &title_id);
    if grouped && let Some(why) = &playthrough.trouble {
        return Err(ImportError::Playthrough(why.clone()));
    }
    // A copy made with several playthroughs: only the one that is chosen now, never the first in its place.
    let own = playthroughs::in_a_copy(source, &title_id, &playthrough.id).map_err(|()| ImportError::OtherPlaythrough)?;
    let discovered = find_source(own.as_deref().unwrap_or(source), &title_id)?;
    let title_dir = playthrough.data_dir.join(&title_id);
    let backups_dir = title_dir.join(BACKUPS);
    let user = target_user();
    let scid = target_scid(&title_id);
    // Held until the import is in place: a game that starts now waits for it.
    let _in_use = save_share::import_beside_no_game(data_dir)
        .map_err(|e| ImportError::Failed(format!("could not lock the saves for import: {e}")))?
        .ok_or(ImportError::GameRunning)?;
    // With the lock nobody chooses another one any more; somebody may have just before.
    if playthroughs::chosen_when(grouped, data_dir, &title_id) != playthrough {
        return Err(ImportError::GameRunning);
    }

    match discovered {
        Source::Containers(from) => {
            // Reject importing from the live `saves/` directory into itself, while
            // allowing players to restore automatic backup folders under
            // `<title_dir>/save-backups/`.
            if is_within(&from, &title_dir.join(SAVES)) {
                return Err(ImportError::SelfImport);
            }
            let taken = containers_to_import(&from)?;
            if !taken.iter().any(|(_, path)| has_committed_version(path)) {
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

            let (applied, set_aside) =
                save_share::apply_instead_of_pending(&title_dir, &staged, &backups_dir)
                    .map_err(ImportError::Failed)?
                    .ok_or_else(|| ImportError::Failed("staged save directory was empty".to_owned()))?;

            Ok(ImportReport {
                containers: Some(taken.len().saturating_sub(applied.damaged.len())),
                files: total_files,
                bytes: total_bytes,
                own_saves: applied.own_saves(),
                backup: applied.backup,
                destination: title_dir.join(SAVES),
                set_aside,
            })
        }
        Source::Zip(zip_path) => {
            let zip_bytes = std::fs::read(&zip_path)?;
            let raw_entries = save_share::read_zip_bytes(&zip_bytes)
                .map_err(|e| ImportError::Failed(format!("invalid zip archive: {e}")))?;

            // Never two players' saves together, never an older copy over a newer one.
            let found = save_share::saves_to_import(raw_entries, &title_id)?;

            std::fs::create_dir_all(&title_dir)?;
            let scratch = ScratchDir::new_in(&title_dir)?;
            let staged = scratch.path().join("staged");
            let mut total_files = 0usize;
            let mut total_bytes = 0u64;
            for rel in &found.damaged {
                std::fs::create_dir_all(staged.join(rel))?;
            }
            for (rel, data) in &found.files {
                let dst = staged.join(rel);
                if let Some(parent) = dst.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&dst, data)?;
                total_files += 1;
                total_bytes += data.len() as u64;
            }

            let (applied, set_aside) =
                save_share::apply_instead_of_pending(&title_dir, &staged, &backups_dir)
                    .map_err(ImportError::Failed)?
                    .ok_or_else(|| ImportError::Failed("staged zip save directory was empty".to_owned()))?;

            Ok(ImportReport {
                containers: None,
                files: total_files,
                bytes: total_bytes,
                own_saves: applied.own_saves(),
                backup: applied.backup,
                destination: title_dir.join(SAVES),
                set_aside,
            })
        }
    }
}

/// CLI entry point for `victory.exe import-save <path> [--data-dir <dir>] [--title-id <id>]`.
pub fn run(source: &Path, data_dir: Option<&Path>, title_id: &str) -> Result<()> {
    let (resolved_data, game_dir) = match (data_dir, xiaohu_core::Config::load()) {
        (Some(dir), cfg) => (dir.to_path_buf(), cfg.ok().and_then(|cfg| cfg.game_dir)),
        (None, cfg) => {
            let cfg = cfg?;
            (cfg.data_dir, cfg.game_dir)
        }
    };
    match import_for_player(&resolved_data, game_dir.as_deref(), title_id, source) {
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
            if !report.own_saves.is_empty() {
                println!("Saves        : {}", report.own_saves);
            }
            if let Some(place) = &report.set_aside {
                let said = xiaohu_core::i18n::format("saves.import_overtaken", &[&place.display()]);
                println!("F1 import    : {said}");
            }
            let playthrough = playthroughs::chosen(&resolved_data, &title_id.trim().to_ascii_uppercase());
            if !playthrough.is_first() {
                println!("Playthrough  : {}", playthrough.name);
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

    /// The manifest of a container with one blob, as the title's saves have it.
    fn manifest_of(folder: &str) -> Vec<u8> {
        let name = folder.split_once('~').unwrap().0;
        let mut manifest = Vec::new();
        for text in [name, "", "data"] {
            manifest.extend_from_slice(&(text.len() as u32).to_le_bytes());
            manifest.extend_from_slice(text.as_bytes());
        }
        manifest
    }

    fn make_container(scid_dir: &Path, name: &str, version: u32, payload: &str) {
        let dir = scid_dir.join(name).join(format!("v{version}"));
        write_file(&dir.join("0"), payload);
        std::fs::write(dir.join("manifest"), manifest_of(name)).unwrap();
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

    /// With another playthrough chosen an import goes there and the first one stays as it
    /// is; a backup made with both gives each its own.
    #[test]
    fn an_import_goes_into_the_chosen_playthrough() {
        let root = TempDir::new("playthrough");
        let data = root.path().join("data");
        let ours = |data: &Path| {
            data.join(DEFAULT_TITLE_ID).join("saves").join(target_user()).join(target_scid(DEFAULT_TITLE_ID))
        };
        make_container(&ours(&data), PLAYER, 5, "first player");
        make_container(&ours(&data), SLOT_15, 9, "100 hours");
        let id = playthroughs::make(&data, DEFAULT_TITLE_ID, "Zweite Runde").unwrap();
        let second = playthroughs::chosen_when(true, &data, DEFAULT_TITLE_ID);
        assert_eq!((second.id.as_str(), second.trouble), (id.as_str(), None));
        let first_before = text_files(&data.join(DEFAULT_TITLE_ID).join("saves"));

        let friend = root.path().join("friend/saves").join(target_user()).join(target_scid(DEFAULT_TITLE_ID));
        make_container(&friend, PLAYER, 1, "their player");
        make_container(&friend, SLOT_15, 1, "their autosave");
        let report = import_save_when(true, &data, DEFAULT_TITLE_ID, &root.path().join("friend")).unwrap();
        assert_eq!(report.destination, second.data_dir.join(DEFAULT_TITLE_ID).join("saves"));
        assert_eq!(read_file(&ours(&second.data_dir).join(SLOT_15).join("v1/0")), "their autosave");
        assert_eq!(text_files(&data.join(DEFAULT_TITLE_ID).join("saves")), first_before);

        // A copy of the whole title folder, as the launcher backs it up.
        let copy = root.path().join("backup");
        copy_dir_counted(&data.join(DEFAULT_TITLE_ID), &copy).unwrap();
        std::fs::write(ours(&second.data_dir).join(SLOT_15).join("v1/0"), "played on").unwrap();
        import_save_when(true, &data, DEFAULT_TITLE_ID, &copy).unwrap();
        assert_eq!(read_file(&ours(&second.data_dir).join(SLOT_15).join("v1/0")), "their autosave");
        assert_eq!(text_files(&data.join(DEFAULT_TITLE_ID).join("saves")), first_before);

        // One without the chosen playthrough never gives the first one's saves for it.
        let third = playthroughs::make(&data, DEFAULT_TITLE_ID, "Third").unwrap();
        assert_eq!(
            import_save_when(true, &data, DEFAULT_TITLE_ID, &copy),
            Err(ImportError::OtherPlaythrough)
        );
        assert!(!data.join(DEFAULT_TITLE_ID).join("playthroughs").join(third).join(DEFAULT_TITLE_ID).join("saves").exists());

        // Back in the first one the backup gives the first one's saves.
        playthroughs::choose(&data, DEFAULT_TITLE_ID, playthroughs::FIRST).unwrap();
        std::fs::write(ours(&data).join(SLOT_15).join("v9/0"), "spoilt").unwrap();
        import_save_when(true, &data, DEFAULT_TITLE_ID, &copy).unwrap();
        assert_eq!(text_files(&data.join(DEFAULT_TITLE_ID).join("saves")), first_before);
        // While the game runs: refused, as ever.
        let _game = save_share::play_with_saves(&data, std::time::Duration::ZERO).unwrap();
        assert_eq!(import_save_when(true, &data, DEFAULT_TITLE_ID, &copy), Err(ImportError::GameRunning));
    }

    fn text_files(dir: &Path) -> Vec<(PathBuf, String)> {
        let mut found = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            if entry.path().is_dir() {
                found.extend(text_files(&entry.path()));
            } else {
                found.push((entry.path(), String::from_utf8_lossy(&std::fs::read(entry.path()).unwrap()).into_owned()));
            }
        }
        found.sort();
        found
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
                manifest_of("Player~333dc56ddffd8ea0"),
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

    const PLAYER: &str = "Player~333dc56ddffd8ea0";
    const SLOT_0: &str = "SARC0000~f3a9b4e1a0576c96";
    const SLOT_15: &str = "SARC0015~f3ad35e1a05a7da0";

    type Entries = Vec<(String, Vec<u8>)>;

    /// A save's files as entries of an archive, below `folder`.
    fn entries_of(folder: &str, container: &str, version: u32, payload: &str) -> Entries {
        let dir = format!("{folder}{container}/v{version}");
        vec![
            (format!("{dir}/manifest"), manifest_of(container)),
            (format!("{dir}/0"), payload.as_bytes().to_vec()),
        ]
    }

    /// A player with one save; returns the data folder and that of the containers.
    fn home_with_saves(home: &TempDir) -> (PathBuf, PathBuf) {
        let data_dir = home.path().join("data");
        let ours = data_dir
            .join(DEFAULT_TITLE_ID)
            .join(SAVES)
            .join(target_user())
            .join(target_scid(DEFAULT_TITLE_ID));
        make_container(&ours, PLAYER, 12, "my player");
        make_container(&ours, SLOT_0, 3, "my slot 0");
        (data_dir, ours)
    }

    fn import_zip(
        home: &TempDir,
        data_dir: &Path,
        entries: &[(String, Vec<u8>)],
    ) -> Result<ImportReport, ImportError> {
        let zip = home.path().join("import.zip");
        save_share::write_zip_file(&zip, entries).unwrap();
        import_save(data_dir, DEFAULT_TITLE_ID, &zip)
    }

    #[test]
    fn a_folder_with_player_and_lowercase_settings_keeps_local_slots_and_settings() {
        let home = TempDir::new("settings-case");
        let (data, ours) = home_with_saves(&home);
        let settings = "SettingsProfileSettings~0b4e25fca06268d0";
        make_container(&ours, settings, 2, "my settings");
        let shared = home.path().join("shared");
        make_container(&shared, PLAYER, 1, "their player");
        let version = shared.join(settings.to_ascii_lowercase()).join("v1");
        write_file(&version.join("0"), "their settings");
        std::fs::write(version.join("manifest"), manifest_of(settings)).unwrap();
        let report = import_save(&data, DEFAULT_TITLE_ID, &shared).unwrap();
        assert_eq!(report.containers, Some(1));
        assert_eq!(read_file(&ours.join(SLOT_0).join("v3/0")), "my slot 0");
        assert_eq!(read_file(&ours.join(settings).join("v2/0")), "my settings");
    }

    #[test]
    fn a_zip_lands_in_the_same_place_whatever_folders_are_around_it() {
        let user = target_user();
        let scid = target_scid(DEFAULT_TITLE_ID);
        for folder in [
            String::new(),
            "Saves/".to_owned(),
            "Saves/My old game/".to_owned(),
            format!("Saves/{scid}/"),
            format!("Saves/{user}/{scid}/"),
            format!("Saves/0009000000000DEF/{scid}/"),
            format!("Saves/{user}/"),
            format!("Saves/7952987A/saves/{user}/{scid}/"),
            format!("Saves\\Xiaohu Save 2026-12-24 10-00-00\\saves\\{user}\\{scid}\\"),
            format!("a/b/c/d/{scid}/"),
        ] {
            let home = TempDir::new("wrapped");
            let (data_dir, ours) = home_with_saves(&home);
            let mut entries = entries_of(&folder, PLAYER, 1, "their player");
            entries.extend(entries_of(&folder, SLOT_15, 2, "their slot 15"));
            entries.push((format!("{folder}readme.txt"), b"hello".to_vec()));
            if let Err(e) = import_zip(&home, &data_dir, &entries) {
                panic!("{folder}: {}", e.message());
            }
            assert_eq!(read_file(&ours.join(PLAYER).join("v1/0")), "their player", "{folder}");
            assert_eq!(read_file(&ours.join(SLOT_15).join("v2/0")), "their slot 15", "{folder}");
            assert!(!ours.join(SLOT_0).exists(), "{folder}: a whole set takes the place of all");
        }
    }

    #[test]
    fn a_zip_without_a_whole_save_changes_nothing() {
        let half = |file: &str| vec![(format!("Saves/{SLOT_0}/{file}"), b"x".to_vec())];
        let cases: Vec<Entries> = vec![
            vec![("Saves/readme.txt".to_owned(), b"hello".to_vec())],
            half("v4/0"),
            half("v4.new/manifest"),
            half("manifest"),
            vec![(format!("Saves/{SLOT_0}/v4/manifest"), Vec::new())],
            vec![("storage/settings/settings.xml".to_owned(), b"<a/>".to_vec())],
            Vec::new(),
        ];
        for entries in cases {
            let home = TempDir::new("no-save");
            let (data_dir, ours) = home_with_saves(&home);
            assert_eq!(
                import_zip(&home, &data_dir, &entries),
                Err(ImportError::NoSave),
                "{entries:?}"
            );
            assert_eq!(read_file(&ours.join(PLAYER).join("v12/0")), "my player");
            assert_eq!(read_file(&ours.join(SLOT_0).join("v3/0")), "my slot 0");
            assert!(
                !data_dir.join(DEFAULT_TITLE_ID).join(BACKUPS).exists(),
                "refused before anything is staged"
            );
        }
    }

    #[test]
    fn a_zip_with_two_playthroughs_is_refused_and_never_mixed() {
        let below = format!("saves/{}/{}/", target_user(), target_scid(DEFAULT_TITLE_ID));
        let other = format!("7952987A/playthroughs/p20261226-133712/7952987A/{below}");
        let home = TempDir::new("two-playthroughs");
        let (data_dir, ours) = home_with_saves(&home);
        let mut entries = entries_of(&other, SLOT_15, 1, "the second one's autosave");
        // One of them alone is taken as ever.
        import_zip(&home, &data_dir, &entries).unwrap();
        let before = text_files(&ours);
        // No save is in both.
        entries.extend(entries_of(&format!("7952987A/{below}"), SLOT_0, 9, "the first one's"));
        assert_eq!(import_zip(&home, &data_dir, &entries), Err(ImportError::ManySets));
        assert_eq!(text_files(&ours), before);
    }

    #[test]
    fn a_zip_of_the_whole_data_folder_gives_the_saves_and_not_the_backups_in_it() {
        let user = target_user();
        let scid = target_scid(DEFAULT_TITLE_ID);
        let live = format!("data/7952987A/saves/{user}/{scid}/");
        let backup = |n: u32| {
            format!("data/7952987A/save-backups/saves-2026122{n}-100000/saves/{user}/{scid}/")
        };
        let home = TempDir::new("whole-data");
        let (data_dir, ours) = home_with_saves(&home);
        let mut entries = entries_of(&backup(1), PLAYER, 20, "older player");
        entries.extend(entries_of(&backup(2), PLAYER, 21, "old player"));
        entries.extend(entries_of(&backup(2), SLOT_0, 9, "a save deleted since"));
        assert_eq!(import_zip(&home, &data_dir, &entries), Err(ImportError::ManySets));
        assert_eq!(read_file(&ours.join(PLAYER).join("v12/0")), "my player");

        entries.extend(entries_of(&live, PLAYER, 5, "their player"));
        entries.extend(entries_of(&live, SLOT_15, 5, "their slot 15"));
        import_zip(&home, &data_dir, &entries).unwrap();
        assert_eq!(read_file(&ours.join(PLAYER).join("v5/0")), "their player");
        assert!(!ours.join(PLAYER).join("v21").exists() && !ours.join(SLOT_0).exists());
    }

    #[test]
    fn a_zip_of_several_players_gives_ours_or_nothing() {
        let scid = target_scid(DEFAULT_TITLE_ID);
        let home = TempDir::new("players");
        let (data_dir, ours) = home_with_saves(&home);
        let of = |user: &str| format!("saves/{user}/{scid}/");
        let mut entries = entries_of(&of("0009000000000ABC"), PLAYER, 1, "one");
        entries.extend(entries_of(&of("0009000000000DEF"), PLAYER, 2, "two"));
        assert_eq!(import_zip(&home, &data_dir, &entries), Err(ImportError::ManyPlayers));
        assert_eq!(read_file(&ours.join(PLAYER).join("v12/0")), "my player");
        entries.extend(entries_of(&of(&target_user()), PLAYER, 3, "ours"));
        import_zip(&home, &data_dir, &entries).unwrap();
        assert_eq!(read_file(&ours.join(PLAYER).join("v3/0")), "ours");
        assert_eq!(read_file(&ours.join(SLOT_0).join("v3/0")), "my slot 0");
    }

    #[test]
    fn a_zip_cut_short_changes_nothing() {
        let home = TempDir::new("cut-zip");
        let (data_dir, ours) = home_with_saves(&home);
        let zip = home.path().join("import.zip");
        let entries = entries_of("saves/", SLOT_0, 1, "their slot 0");
        save_share::write_zip_file(&zip, &entries).unwrap();
        let whole = std::fs::read(&zip).unwrap();
        for part in [0, 3, whole.len() / 2, whole.len() - 1] {
            std::fs::write(&zip, &whole[..part]).unwrap();
            let got = import_save(&data_dir, DEFAULT_TITLE_ID, &zip);
            assert!(matches!(got, Err(ImportError::Failed(_))), "{part} bytes: {got:?}");
            assert_eq!(read_file(&ours.join(SLOT_0).join("v3/0")), "my slot 0");
        }
    }

    #[test]
    fn a_backup_from_the_time_on_id_0_is_ours() {
        let user = target_user();
        let zero = save_share::scid_for_title("00000000");
        for from_folder in [false, true] {
            let home = TempDir::new("zero-backup");
            let (data_dir, ours) = home_with_saves(&home);
            if from_folder {
                let backup = data_dir.join(DEFAULT_TITLE_ID).join(BACKUPS).join("zero-id-recovery-1");
                make_container(&backup.join(SAVES).join(&user).join(&zero), SLOT_15, 1, "my old slot 15");
                import_save(&data_dir, DEFAULT_TITLE_ID, &backup).unwrap();
            } else {
                let entries = entries_of(&format!("saves/{user}/{zero}/"), SLOT_15, 1, "my old slot 15");
                import_zip(&home, &data_dir, &entries).unwrap();
            }
            assert_eq!(read_file(&ours.join(SLOT_15).join("v1/0")), "my old slot 15");
            assert_eq!(read_file(&ours.join(SLOT_0).join("v3/0")), "my slot 0");
        }
    }

    #[test]
    fn an_import_puts_the_one_that_waits_from_the_menu_aside() {
        for from_folder in [false, true] {
            let home = TempDir::new("overtakes");
            let (data_dir, ours) = home_with_saves(&home);
            let title_dir = data_dir.join(DEFAULT_TITLE_ID);
            let pending = title_dir.join("import-pending");
            let waiting = |root: &Path| {
                root.join(SAVES).join(target_user()).join(target_scid(DEFAULT_TITLE_ID)).join(SLOT_0).join("v9/0")
            };
            make_container(waiting(&pending).ancestors().nth(3).unwrap(), SLOT_0, 9, "staged in the menu");
            let shared = home.path().join("shared");
            make_container(&shared, SLOT_15, 1, "their slot 15");
            let import = || {
                if from_folder {
                    import_save(&data_dir, DEFAULT_TITLE_ID, &shared)
                } else {
                    import_zip(&home, &data_dir, &entries_of("", SLOT_15, 1, "their slot 15"))
                }
            };
            // This one fails: that one waits as before.
            write_file(&title_dir.join(BACKUPS), "a file in the way");
            assert!(matches!(import(), Err(ImportError::Failed(_))));
            assert_eq!(read_file(&waiting(&pending)), "staged in the menu");
            assert!(!ours.join(SLOT_15).exists());

            std::fs::remove_file(title_dir.join(BACKUPS)).unwrap();
            let place = import().unwrap().set_aside.expect("put aside");
            assert_eq!(read_file(&waiting(&place)), "staged in the menu");
            assert!(!pending.exists());
            // The next start finds nothing to put over it.
            assert_eq!(save_share::import_at_start(&data_dir, DEFAULT_TITLE_ID), Ok(Default::default()));
            assert_eq!(read_file(&ours.join(SLOT_15).join("v1/0")), "their slot 15");
            assert_eq!(read_file(&ours.join(SLOT_0).join("v3/0")), "my slot 0");
            assert_eq!(import().unwrap().set_aside, None);
        }
    }

    #[test]
    fn an_old_install_with_its_saves_under_id_0_is_found_from_every_folder() {
        let root = TempDir::new("zero-install");
        let data = root.path().join("data");
        let zero = data.join(ZERO_TITLE_ID).join(SAVES).join(target_user()).join(target_scid(ZERO_TITLE_ID));
        make_container(&zero, PLAYER, 4, "their player");
        // A later start has made the folder of the title's own ID.
        for ours_too in [false, true] {
            if ours_too {
                std::fs::create_dir_all(data.join(DEFAULT_TITLE_ID).join(SAVES).join(target_user())).unwrap();
            }
            for picked in [root.path().to_path_buf(), data.clone(), data.join(ZERO_TITLE_ID)] {
                assert_eq!(
                    find_source(&picked, DEFAULT_TITLE_ID),
                    Ok(Source::Containers(zero.clone())),
                    "{}",
                    picked.display()
                );
            }
        }
        // With saves under the title's own ID, those count.
        let ours = data.join(DEFAULT_TITLE_ID).join(SAVES).join(target_user()).join(target_scid(DEFAULT_TITLE_ID));
        make_container(&ours, PLAYER, 5, "their newer player");
        assert_eq!(find_source(root.path(), DEFAULT_TITLE_ID), Ok(Source::Containers(ours)));
        // Without any save it is no other title's.
        let empty = TempDir::new("zero-empty");
        std::fs::create_dir_all(empty.path().join("data").join(ZERO_TITLE_ID).join(SAVES)).unwrap();
        assert_eq!(find_source(empty.path(), DEFAULT_TITLE_ID), Err(ImportError::NoSave));
    }

    #[test]
    fn a_player_still_on_id_0_is_told_instead_of_importing_where_the_game_does_not_look() {
        let home = TempDir::new("on-zero");
        let (data_dir, ours) = home_with_saves(&home);
        let shared = home.path().join("shared");
        make_container(&shared, SLOT_15, 1, "their slot 15");
        let (named, unnamed) = (home.path().join("named"), home.path().join("unnamed"));
        write_file(&named.join("MicrosoftGame.config"), "<Game><TitleId>7952987A</TitleId></Game>");
        write_file(&unnamed.join("MicrosoftGame.Config.txt"), "<Game><TitleId>7952987A</TitleId></Game>");
        let import = |game: Option<&Path>| import_for_player(&data_dir, game, DEFAULT_TITLE_ID, &shared);

        let zero = data_dir.join(ZERO_TITLE_ID).join(SAVES).join(target_user()).join(target_scid(ZERO_TITLE_ID));
        make_container(&zero, SLOT_0, 8, "played on ID 0");
        for game in [None, Some(&*unnamed)] {
            assert_eq!(import(game), Err(ImportError::PlaysOnZeroId));
        }
        assert!(!ours.join(SLOT_15).exists() && !data_dir.join(DEFAULT_TITLE_ID).join(BACKUPS).exists());
        // The manifest names the ID: the game plays from its folder, whatever is left in 00000000.
        import(Some(&*named)).unwrap();
        assert_eq!(read_file(&ours.join(SLOT_15).join("v1/0")), "their slot 15");
        // But with none there yet, the next start brings those of 00000000 over, and an import would stop that.
        std::fs::remove_dir_all(data_dir.join(DEFAULT_TITLE_ID)).unwrap();
        assert_eq!(import(Some(&*named)), Err(ImportError::PlaysOnZeroId));
        assert!(!data_dir.join(DEFAULT_TITLE_ID).exists());
        // Brought over: the ID is the player's from now on.
        make_container(&ours, SLOT_0, 8, "played on ID 0");
        let backups = data_dir.join(DEFAULT_TITLE_ID).join(BACKUPS);
        std::fs::create_dir_all(backups.join("zero-id-recovery-20261225-101010")).unwrap();
        import(None).unwrap();
        assert_eq!(read_file(&ours.join(SLOT_0).join("v8/0")), "played on ID 0");
    }

    #[test]
    fn a_damaged_slot_in_a_whole_set_leaves_the_players_own() {
        let whole = entries_of("set/", SLOT_15, 1, "their slot 15");
        let damaged: Vec<(&str, Entries)> = vec![
            ("its blob is missing", whole[..1].to_vec()),
            ("its blob is empty", vec![whole[0].clone(), (whole[1].0.clone(), Vec::new())]),
            ("no manifest", whole[1..].to_vec()),
            ("an empty manifest", vec![(whole[0].0.clone(), Vec::new()), whole[1].clone()]),
            ("never finished", vec![(format!("set/{SLOT_15}/v1.new/0"), b"x".to_vec())]),
            ("an empty folder", vec![(format!("set/{SLOT_15}/"), Vec::new())]),
        ];
        for (what, slot) in damaged {
            for from_folder in [false, true] {
                let home = TempDir::new("set-damaged");
                let (data_dir, ours) = home_with_saves(&home);
                make_container(&ours, SLOT_15, 7, "my slot 15");
                let mut entries = entries_of("set/", PLAYER, 1, "their player");
                entries.extend(entries_of("set/", "SARC0003~f3a9b3e1a0576ae3", 1, "their slot 3"));
                entries.extend(slot.clone());
                let report = if from_folder {
                    for (name, data) in &entries {
                        let path = home.path().join(name);
                        if name.ends_with('/') {
                            std::fs::create_dir_all(path).unwrap();
                        } else {
                            write_file(&path, "");
                            std::fs::write(path, data).unwrap();
                        }
                    }
                    import_save(&data_dir, DEFAULT_TITLE_ID, &home.path().join("set"))
                } else {
                    import_zip(&home, &data_dir, &entries)
                }
                .unwrap();
                let said = &report.own_saves;
                assert_eq!(read_file(&ours.join(SLOT_15).join("v7/0")), "my slot 15", "{what}: {said}");
                assert_eq!(read_file(&ours.join(PLAYER).join("v1/0")), "their player", "{what}");
                assert!(!ours.join(SLOT_0).exists(), "{what}: the set is whole but for that slot");
                assert!(said.contains("damaged in the import and left out: SARC0015"), "{what}: {said}");
                assert!(said.contains("only in the backup: SARC0000"), "{what}: {said}");
                if from_folder {
                    assert_eq!(report.containers, Some(2), "{what}");
                }
            }
        }
    }

    #[test]
    fn an_unusable_save_lock_stops_both_import_paths_and_not_the_game() {
        let home = TempDir::new("no-save-lock");
        let (data, ours) = home_with_saves(&home);
        let pending = data.join(DEFAULT_TITLE_ID).join("import-pending/saves/waiting");
        write_file(&pending, "staged");
        let shared = home.path().join("shared");
        make_container(&shared, SLOT_0, 1, "their slot");
        let lock = data.join(".saves-in-use");
        std::fs::create_dir(&lock).unwrap();
        assert!(matches!(save_share::play_with_saves(&data, std::time::Duration::ZERO), Ok(None)));
        assert!(matches!(import_save(&data, DEFAULT_TITLE_ID, &shared), Err(ImportError::Failed(_))));
        let entries = entries_of("", SLOT_0, 1, "their slot");
        assert!(matches!(import_zip(&home, &data, &entries), Err(ImportError::Failed(_))));
        assert_eq!(read_file(&ours.join(SLOT_0).join("v3/0")), "my slot 0");
        assert_eq!(read_file(&pending), "staged");
        std::fs::remove_dir(lock).unwrap();
        assert!(save_share::play_with_saves(&data, std::time::Duration::ZERO).unwrap().is_some());
    }

    #[test]
    fn an_import_beside_a_running_game_is_refused_and_a_start_waits_for_an_import() {
        use std::time::Duration;
        for from_folder in [false, true] {
            let home = TempDir::new("game-runs");
            let (data_dir, ours) = home_with_saves(&home);
            let shared = home.path().join("shared");
            make_container(&shared, SLOT_15, 1, "their slot 15");
            let import = || {
                if from_folder {
                    import_save(&data_dir, DEFAULT_TITLE_ID, &shared)
                } else {
                    import_zip(&home, &data_dir, &entries_of("", SLOT_15, 1, "their slot 15"))
                }
            };
            let game = save_share::play_with_saves(&data_dir, Duration::ZERO).unwrap();
            assert!(game.is_some());
            assert_eq!(import(), Err(ImportError::GameRunning));
            assert!(!ours.join(SLOT_15).exists());
            assert!(!data_dir.join(DEFAULT_TITLE_ID).join(BACKUPS).exists());

            // The game has ended: the import goes through, and lets go of the saves.
            drop(game);
            import().unwrap();
            assert_eq!(read_file(&ours.join(SLOT_15).join("v1/0")), "their slot 15");
            assert_eq!(read_file(&ours.join(SLOT_0).join("v3/0")), "my slot 0");
            assert!(save_share::play_with_saves(&data_dir, Duration::ZERO).unwrap().is_some());

            let importing = save_share::import_beside_no_game(&data_dir).unwrap().unwrap();
            assert!(save_share::play_with_saves(&data_dir, Duration::ZERO).is_err());
            let ends = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                drop(importing);
            });
            assert!(save_share::play_with_saves(&data_dir, Duration::from_secs(20)).unwrap().is_some());
            ends.join().unwrap();
        }
    }

    /// Makes `link` a junction to `target`, which needs no rights of its own.
    #[cfg(windows)]
    fn junction(link: &Path, target: &Path) {
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([link, target])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }

    #[cfg(windows)]
    #[test]
    fn a_link_among_the_saves_or_in_the_import_changes_nothing() {
        for (what, own_link) in [("a slot", true), ("a slot", false), ("the user", true)] {
            let home = TempDir::new("links");
            let (data_dir, ours) = home_with_saves(&home);
            let shared = home.path().join("shared");
            make_container(&shared, PLAYER, 1, "their player");
            make_container(&shared, SLOT_15, 1, "their slot 15");
            let link = match (own_link, what) {
                (true, "a slot") => ours.join(SLOT_0),
                (true, _) => ours.parent().unwrap().to_path_buf(),
                (false, _) => shared.join(SLOT_15),
            };
            let elsewhere = home.path().join("elsewhere");
            std::fs::rename(&link, &elsewhere).unwrap();
            junction(&link, &elsewhere);
            let got = import_save(&data_dir, DEFAULT_TITLE_ID, &shared);
            let Err(ImportError::Failed(why)) = got else { panic!("{what}: {got:?}") };
            assert!(why.contains(&*link.to_string_lossy()) && why.contains("is a link"), "{why}");
            assert_eq!(read_file(&ours.join(PLAYER).join("v12/0")), "my player");
            assert_eq!(read_file(&ours.join(SLOT_0).join("v3/0")), "my slot 0");
            assert!(!data_dir.join(DEFAULT_TITLE_ID).join(BACKUPS).exists());

            // The folder itself in the link's place: the backup has what the answer says.
            std::fs::remove_dir(&link).unwrap();
            std::fs::rename(&elsewhere, &link).unwrap();
            let report = import_save(&data_dir, DEFAULT_TITLE_ID, &shared).unwrap();
            assert!(report.own_saves.contains("only in the backup: SARC0000"), "{}", report.own_saves);
            let zip = save_share::read_zip_bytes(&std::fs::read(report.backup.unwrap()).unwrap()).unwrap();
            assert!(zip.iter().any(|(k, v)| k.contains(SLOT_0) && v == b"my slot 0"));
        }
    }

    /// Saves from a disc or a write-protected folder: what is put in place must be
    /// the game's to write, or a save on a drive without hard links fails for good.
    #[cfg(windows)]
    #[test]
    fn read_only_saves_are_imported_without_their_mark() {
        let home = TempDir::new("read-only");
        let (data_dir, ours) = home_with_saves(&home);
        let shared = home.path().join("shared");
        make_container(&shared, SLOT_15, 1, "their slot 15");
        let marked = |path: &Path| std::fs::metadata(path).unwrap().permissions().readonly();
        let own = ours.join(SLOT_0).join("v3").join("0");
        let theirs = shared.join(SLOT_15).join("v1");
        for file in [theirs.join("0"), theirs.join("manifest"), own.clone()] {
            let mut permissions = std::fs::metadata(&file).unwrap().permissions();
            permissions.set_readonly(true);
            std::fs::set_permissions(&file, permissions).unwrap();
        }
        import_save(&data_dir, DEFAULT_TITLE_ID, &shared).unwrap();
        let now = ours.join(SLOT_15).join("v1");
        assert_eq!(read_file(&now.join("0")), "their slot 15");
        assert_eq!(read_file(&own), "my slot 0");
        for file in [now.join("0"), now.join("manifest"), own] {
            assert!(!marked(&file), "{}", file.display());
        }
        assert!(marked(&theirs.join("0")), "the source stays as it is");
        let left: Vec<String> = std::fs::read_dir(data_dir.join(DEFAULT_TITLE_ID))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with('.'))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn a_folder_with_one_save_keeps_the_others_and_one_cut_short_is_left_out() {
        let home = TempDir::new("folder-one");
        let (data_dir, ours) = home_with_saves(&home);
        let shared = home.path().join("shared");
        make_container(&shared, SLOT_15, 1, "their slot 15");
        make_container(&shared, SLOT_0, 9, "half of a slot 0");
        std::fs::remove_file(shared.join(SLOT_0).join("v9/0")).unwrap();
        let report = import_save(&data_dir, DEFAULT_TITLE_ID, &shared).unwrap();
        assert_eq!(read_file(&ours.join(SLOT_15).join("v1/0")), "their slot 15");
        assert_eq!(read_file(&ours.join(PLAYER).join("v12/0")), "my player");
        assert_eq!(read_file(&ours.join(SLOT_0).join("v3/0")), "my slot 0");
        assert!(
            report.own_saves.contains("damaged in the import and left out: SARC0000"),
            "{}",
            report.own_saves
        );
        assert!(report.backup.is_some());
    }
}
