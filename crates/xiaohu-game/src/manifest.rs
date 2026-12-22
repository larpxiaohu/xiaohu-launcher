//! Case-tolerant title manifest lookup (`MicrosoftGame.config` with
//! `MicrosoftGame.Config.txt` fallback).

use std::path::{Path, PathBuf};

/// Preferred manifest filename (matched case-insensitively).
pub const PRIMARY_MANIFEST: &str = "MicrosoftGame.config";
/// Fallback manifest filename when renamed with a `.txt` suffix (matched case-insensitively).
pub const FALLBACK_MANIFEST: &str = "MicrosoftGame.Config.txt";

/// Finds the title manifest file inside `dir`, matching `MicrosoftGame.config`
/// case-insensitively first and falling back to `MicrosoftGame.Config.txt`
/// case-insensitively. Never opens file contents.
pub fn find_title_manifest(dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut primary_exact: Option<PathBuf> = None;
    let mut primary_ci: Option<(String, PathBuf)> = None;
    let mut fallback_exact: Option<PathBuf> = None;
    let mut fallback_ci: Option<(String, PathBuf)> = None;

    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.eq_ignore_ascii_case(PRIMARY_MANIFEST) {
            if !entry.file_type().ok().is_some_and(|ft| ft.is_file() || ft.is_symlink()) {
                continue;
            }
            if name_str == PRIMARY_MANIFEST {
                primary_exact = Some(entry.path());
            } else {
                let candidate = (name_str.to_owned(), entry.path());
                if primary_ci.as_ref().is_none_or(|cur| candidate.0 < cur.0) {
                    primary_ci = Some(candidate);
                }
            }
        } else if name_str.eq_ignore_ascii_case(FALLBACK_MANIFEST) {
            if !entry.file_type().ok().is_some_and(|ft| ft.is_file() || ft.is_symlink()) {
                continue;
            }
            if name_str == FALLBACK_MANIFEST {
                fallback_exact = Some(entry.path());
            } else {
                let candidate = (name_str.to_owned(), entry.path());
                if fallback_ci.as_ref().is_none_or(|cur| candidate.0 < cur.0) {
                    fallback_ci = Some(candidate);
                }
            }
        }
    }

    primary_exact
        .or_else(|| primary_ci.map(|(_, p)| p))
        .or(fallback_exact)
        .or_else(|| fallback_ci.map(|(_, p)| p))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!(
                "xiaohu-manifest-{label}-{}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn matches_case_insensitive_config_before_txt_fallback() {
        let dir = TempDir::new("precedence");
        std::fs::write(dir.0.join("microsoftgame.config.txt"), "<Game/>").unwrap();
        let found = find_title_manifest(&dir.0).expect("txt fallback");
        assert!(
            found
                .file_name()
                .unwrap()
                .to_string_lossy()
                .eq_ignore_ascii_case(FALLBACK_MANIFEST)
        );

        std::fs::write(dir.0.join("MICROSOFTGAME.CONFIG"), "<Game/>").unwrap();
        let found2 = find_title_manifest(&dir.0).expect("config preferred over txt");
        assert!(
            found2
                .file_name()
                .unwrap()
                .to_string_lossy()
                .eq_ignore_ascii_case(PRIMARY_MANIFEST)
        );
    }

    #[test]
    fn returns_none_for_missing_or_unrelated_files() {
        let dir = TempDir::new("empty");
        std::fs::write(dir.0.join("other.config"), "<Game/>").unwrap();
        assert_eq!(find_title_manifest(&dir.0), None);
        assert_eq!(find_title_manifest(&dir.0.join("nonexistent")), None);
    }
}
