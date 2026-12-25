//! The switch registry: every `XIAOHU_*` name `docs/environment-variables.md`
//! promises must be mentioned somewhere in the code. This is a drift check on
//! source mentions, not a proof that a switch is consumed (see below).
//!
//! The docs file is the registry of the layer's environment switches: what a
//! person may set, what values it takes and what it does. A row for a switch
//! nobody reads is worse than no row, because it tells someone to set something
//! that changes nothing, and it survives a refactor of the code that removed the
//! reading. This test checks that direction: each name written in the registry
//! appears, as a whole name, in the code of a Rust source of this workspace.
//!
//! What counts as "in the code": a name outside a `//` comment (doc comments
//! included), with no identifier character directly before or after it, so a
//! row for `XIAOHU_FOO` is not kept green by `XIAOHU_FOO_BAR` or by a comment left
//! behind when the reading was removed. It is still a textual check, not proof
//! of an environment read: a name in a string that is never passed to
//! `std::env::var` passes, as does one in a `/* */` block. This file is not
//! scanned, so its own fixtures cannot satisfy a row.
//!
//! The other direction - switches the code reads that the registry does not
//! name - is a known debt, roughly ninety names today (the record and capture
//! switches, the panel's, the diagnostics' and the dump folders). Making it a
//! failure would mean writing ninety rows at once, so it is not asserted here;
//! a new switch should still be documented, as the contribution rules ask.
//!
//! Rust sources (`crates/`, `apps/`, including `build.rs`) and launcher
//! PowerShell scripts (`scripts/*.ps1`) are scanned: a switch read in Rust is
//! found through the Rust side (outside `//` comments), and a
//! `victory-settings.txt` key consumed only by a launcher script (such as
//! `XIAOHU_NV_DXCACHE_DIR` / `XIAOHU_NV_DXCACHE_MB`) is found in its `.ps1`
//! code (outside `#` comments). A switch read through a name built at runtime
//! (`format!("XIAOHU_{..}")` or `"XIAOHU_$name"`) is not found, and a row for
//! one must name the full name in source code, as the other switches do.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The workspace root: crates/xiaohu-core -> the repository.
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .expect("the workspace root resolves")
}

fn ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// `XIAOHU_` plus upper-case letters, digits and underscores, as a whole word:
/// the names a switch reads. `XIAOHU_*` in prose is not a name and is not
/// matched, nor is a name inside a longer identifier (`MYXIAOHU_X`).
fn names(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for line in text.lines() {
        let bytes = line.as_bytes();
        let mut at = 0usize;
        while let Some(i) = line[at..].find("XIAOHU_") {
            let start = at + i;
            let mut end = start + "XIAOHU_".len();
            while end < bytes.len() && (bytes[end].is_ascii_uppercase() || bytes[end].is_ascii_digit() || bytes[end] == b'_') {
                end += 1;
            }
            let whole = (start == 0 || !ident(bytes[start - 1])) && (end == bytes.len() || !ident(bytes[end]));
            // `XIAOHU_KEEP_*` names a family, not a switch.
            let pattern = bytes[end - 1] == b'_' || bytes.get(end) == Some(&b'*');
            if whole && !pattern && end > start + "XIAOHU_".len() {
                out.insert(line[start..end].to_owned());
            }
            at = end;
        }
    }
    out
}

/// A Rust source's lines with everything from `//` on dropped: the names its
/// code holds, not the ones its comments mention.
fn code(source: &str) -> String {
    source.lines().map(|line| line.split("//").next().unwrap_or_default()).collect::<Vec<_>>().join("\n")
}

/// A PowerShell script's lines with everything from `#` on dropped: the names
/// its code holds, not the ones its comments mention.
fn ps1_code(source: &str) -> String {
    source.lines().map(|line| line.split('#').next().unwrap_or_default()).collect::<Vec<_>>().join("\n")
}

/// The names in the code of every file with extension `ext` under `dirs`,
/// skipping `skip`, stripped of line comments via `strip`.
fn read_names_with(dirs: &[PathBuf], skip: &Path, ext: &str, strip: fn(&str) -> String) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut stack: Vec<PathBuf> = dirs.to_vec();
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == ext)
                && path.canonicalize().ok().as_deref() != Some(skip)
                && let Ok(one) = std::fs::read_to_string(&path)
            {
                found.extend(names(&strip(&one)));
            }
        }
    }
    found
}

/// The names in the code of every `.rs` under `dirs`, but `skip`, in one pass.
fn read_names(dirs: &[PathBuf], skip: &Path) -> BTreeSet<String> {
    read_names_with(dirs, skip, "rs", code)
}

/// The names in the code of every `.ps1` under `dirs`, in one pass.
fn read_script_names(dirs: &[PathBuf]) -> BTreeSet<String> {
    read_names_with(dirs, Path::new("/nonexistent"), "ps1", ps1_code)
}

/// This file, which is not scanned.
fn this_file() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("switch_registry.rs")
        .canonicalize()
        .expect("this test's own file resolves")
}

/// Every name the registry promises is mentioned in the code: a drift check on
/// source text, not proof of an environment read.
#[test]
fn every_documented_switch_is_mentioned_in_the_code() {
    let workspace = root();
    let registry = workspace.join("docs/environment-variables.md");
    let documented = names(&std::fs::read_to_string(&registry).expect("the switch registry is readable"));
    assert!(!documented.is_empty(), "the registry names no switch at all: something is wrong here");

    let mut mentioned = read_names(&[workspace.join("crates"), workspace.join("apps")], &this_file());
    mentioned.extend(read_script_names(&[workspace.join("scripts")]));
    let missing: Vec<&str> = documented.difference(&mentioned).map(String::as_str).collect();
    assert!(
        missing.is_empty(),
        "{} documented switch(es) are mentioned nowhere in the code of the Rust sources or launcher scripts: {}\nA row that no code \
         reads tells someone to set something that changes nothing. Document the switch's reading, or drop the row.",
        missing.len(),
        missing.join(", ")
    );
}

/// The switch a table row of the registry is for: the name alone in its first cell.
fn row_name(line: &str) -> Option<&str> {
    let (cell, _) = line.strip_prefix("| `")?.split_once("` |")?;
    (cell.starts_with("XIAOHU_") && cell.bytes().all(ident)).then_some(cell)
}

/// Two branches that both changed a row left it there twice, each with a part of
/// what was to be said.
#[test]
fn every_switch_has_one_row() {
    let registry = std::fs::read_to_string(root().join("docs/environment-variables.md")).expect("the switch registry is readable");
    let (mut seen, mut twice) = (BTreeSet::new(), Vec::new());
    for name in registry.lines().filter_map(row_name) {
        if !seen.insert(name) {
            twice.push(name);
        }
    }
    assert!(seen.len() > 500, "only {} rows: the scan reads nothing", seen.len());
    assert!(twice.is_empty(), "more than one row: {}", twice.join(", "));
}

fn set(of: &[&str]) -> BTreeSet<String> {
    of.iter().map(|s| (*s).to_owned()).collect()
}

/// The names a row promises are the names a switch reads, not a sentence that
/// merely looks like one: `XIAOHU_*` is prose, and a name cut short is not a switch.
#[test]
fn prose_is_not_read_as_a_switch_name() {
    assert_eq!(names("Set these in `Xiaohu\\bin\\launch.ps1` (`XIAOHU_*`):"), set(&[]));
    assert_eq!(names("`XIAOHU_DLC` and `xiaohu_dlc`"), set(&["XIAOHU_DLC"]));
    assert_eq!(names("XIAOHU"), set(&[]), "XIAOHU_ alone is not a name");
    assert_eq!(names("`XIAOHU_RECORD_CHUNK_MB`"), set(&["XIAOHU_RECORD_CHUNK_MB"]));
    assert_eq!(names("two on one line: XIAOHU_A XIAOHU_B"), set(&["XIAOHU_A", "XIAOHU_B"]));
    assert_eq!(names("XIAOHU_A twice: XIAOHU_A"), set(&["XIAOHU_A"]), "a repeated name is counted once");
    assert_eq!(names("the `XIAOHU_KEEP_*` switches and XIAOHU_DUMP_"), set(&[]), "a family is not a switch");
}

/// The stale rows the reviews of #1829 named: a longer name, a name inside an
/// identifier and a comment left behind do not keep a row green.
#[test]
fn only_a_whole_name_in_code_counts_as_read() {
    let read = names(&code(
        "let x = std::env::var(\"XIAOHU_FOO_BAR\");\nconst MYXIAOHU_BAZ: u8 = 0;\n// XIAOHU_GONE was read here\n/// XIAOHU_DOC too\nlet y = var(\"XIAOHU_KEPT\"); // XIAOHU_TAIL",
    ));
    assert_eq!(read, set(&["XIAOHU_FOO_BAR", "XIAOHU_KEPT"]));
    assert!(!read.contains("XIAOHU_FOO"), "a prefix of a longer name is not that name");
}

#[test]
fn script_code_ignores_hash_comments() {
    let read = names(&ps1_code(
        "# XIAOHU_COMMENT_ONLY\n$dir = & $pick @('XIAOHU_NV_DXCACHE_DIR', 'VICTORY_NV_DXCACHE_DIR') # XIAOHU_TRAILING\n",
    ));
    assert_eq!(read, set(&["XIAOHU_NV_DXCACHE_DIR"]));
}

/// This file is left out of the scan, so its fixtures cannot satisfy a row.
#[test]
fn the_scan_leaves_this_file_out() {
    let here = this_file();
    let dir = here.parent().expect("tests/").to_path_buf();
    let with = read_names(std::slice::from_ref(&dir), Path::new("/nonexistent"));
    let without = read_names(&[dir], &here);
    assert!(with.contains("XIAOHU_FOO_BAR"), "the fixtures are in this file's code");
    assert!(!without.contains("XIAOHU_FOO_BAR"), "and not read once the file is skipped");
}
