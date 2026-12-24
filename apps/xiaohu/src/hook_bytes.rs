//! Tests only: the bytes the hooks expect of the title, against the title as
//! the loader leaves it. The loader rewrites every load of the thread's TLS
//! array (`xiaohu_loader::title_code_matches`) before any hook looks, so a
//! table that holds such a load as the file has it is never found, and its
//! hook refuses to start.
//!
//! The tables are read from the sources: a new one is seen without a line here.

use std::path::{Path, PathBuf};

/// The files with a table that holds such a load, one each, whose check knows
/// the rewrite.
const KNOW_THE_REWRITE: [&str; 3] = [
    "apps/xiaohu/src/subrender/schedule/patches.rs",
    "crates/xiaohu-game/src/rt_local_shadows.rs",
    "crates/xiaohu-hle/src/water_order.rs",
];
/// The rewrite itself and this file: their bytes are no hook's.
const NOT_READ: [&str; 2] = ["crates/xiaohu-loader/src/tls.rs", "apps/xiaohu/src/hook_bytes.rs"];
const LOAD_LEN: isize = 9;

/// Five or more literal bytes in square brackets.
struct Table {
    line: usize,
    /// The place in the title, where it stands beside them: `rva: 0x.., name:
    /// &[..]` or `(0x.., &[..]`.
    rva: Option<usize>,
    bytes: Vec<u8>,
}

fn number(word: &str) -> Option<usize> {
    let word = word.trim();
    let word = word.strip_suffix("u8").unwrap_or(word).replace('_', "");
    match word.strip_prefix("0x") {
        Some(hex) => usize::from_str_radix(hex, 16).ok(),
        None => word.parse().ok(),
    }
}

/// The place named just before a table, `before` being the text up to it.
fn rva_before(before: &str) -> Option<usize> {
    let part = &before[before.rfind(['{', '(']).map_or(0, |at| at + 1)..];
    let word = if let Some(at) = part.find("rva:") {
        let longer_name = part[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_');
        let rest = &part[at + 4..];
        // A second table after the place is what is written there.
        if longer_name || rest.contains(['[', '}']) {
            return None;
        }
        rest.split(',').next()?
    } else {
        let (first, rest) = part.split_once(',')?;
        if !matches!(rest.trim(), "" | "&") {
            return None;
        }
        first
    };
    if word.trim().starts_with("0x") { number(word) } else { None }
}

/// The tables of a source file, its comments and its test module left out.
fn tables(source: &str) -> Vec<Table> {
    let text = source.lines().map(|line| line.split("//").next().unwrap_or("")).collect::<Vec<_>>().join("\n");
    let test_module = text
        .match_indices("#[cfg(test)]")
        .find(|&(at, mark)| {
            let item = text[at + mark.len()..].trim_start().lines().next().unwrap_or("").trim_end();
            item.contains("mod ") && item.ends_with('{')
        })
        .map_or(text.len(), |(at, _)| at);
    let text = &text[..test_module];
    let mut found = Vec::new();
    for (open, _) in text.match_indices('[') {
        let inner = &text[open + 1..];
        let Some(end) = inner.find(['[', ']', ';']) else { break };
        if !inner[end..].starts_with(']') {
            continue;
        }
        let words = inner[..end].split(',').map(str::trim).filter(|word| !word.is_empty());
        let bytes = words.map(|word| number(word).and_then(|n| u8::try_from(n).ok())).collect::<Option<Vec<u8>>>();
        let Some(bytes) = bytes.filter(|bytes| bytes.len() >= 5) else { continue };
        let before = &text[..open];
        found.push(Table { line: before.matches('\n').count() + 1, rva: rva_before(before), bytes });
    }
    found
}

/// Whether `bytes` hold a load the loader rewrites (`mov r64, gs:[0x58]`), or
/// begin or end inside one.
fn touches_a_load(bytes: &[u8]) -> bool {
    let is = |k: isize, b: u8| match k {
        0 => b == 0x65,
        1 => b == 0x48 || b == 0x4C,
        2 => b == 0x8B,
        3 => b & 0xC7 == 0x04,
        4 => b == 0x25,
        5 => b == 0x58,
        _ => b == 0,
    };
    let len = bytes.len() as isize;
    (1 - LOAD_LEN..len).any(|first| {
        let mut shown = (0..LOAD_LEN).filter(|&k| (0..len).contains(&(first + k)));
        // A few bytes at an edge are alike by chance.
        let enough = if first < 0 { 5 } else { 2 };
        shown.clone().count() >= enough && shown.all(|k| is(k, bytes[(first + k) as usize]))
    })
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let path = entry.expect("a folder entry").path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") && path.file_name().is_some_and(|n| n != "tests.rs") {
            out.push(path);
        }
    }
}

/// Every table of the sources under `apps` and `crates`, with its file.
fn all_tables() -> Vec<(String, Table)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    for group in ["apps", "crates"] {
        for package in std::fs::read_dir(root.join(group)).expect("the sources") {
            let src = package.expect("a folder entry").path().join("src");
            if src.is_dir() {
                rust_files(&src, &mut files);
            }
        }
    }
    files.sort();
    let mut all = Vec::new();
    for path in files {
        let name = path.strip_prefix(&root).expect("under the root").to_string_lossy().replace('\\', "/");
        if !NOT_READ.contains(&name.as_str()) {
            let source = std::fs::read_to_string(&path).expect("a source file");
            all.extend(tables(&source).into_iter().map(|table| (name.clone(), table)));
        }
    }
    all
}

#[test]
fn tables_are_read_from_a_source_text() {
    let source = "
        const A: [u8; 5] = [0x56, 0x48, 0x83, 0xEC, 40]; // [1, 2, 3, 4, 5]
        F { rva: 0x43C_3890, entry: &[0x8B, 0x51, 0x18, 0x48, 0x8B], rip_relative: &[1, 2, 3, 4, 5] },
        F { branch_rva: 0x10, old: [1, 2, 3, 4, 5] },
        (0x395980, &[1, 2, 3, 4, 5, 6], \"name\"), (LOCK, &[1, 2, 3, 4, 5]),
        [1, 2, 3], [0x100, 2, 3, 4, 5], [a, 2, 3, 4, 5],
#[cfg(test)]
mod tests {
    [1, 2, 3, 4, 5]
";
    let found: Vec<_> = tables(source).into_iter().map(|t| (t.line, t.rva, t.bytes.len())).collect();
    assert_eq!(
        found,
        [(2, None, 5), (3, Some(0x43C_3890), 5), (3, None, 5), (4, None, 5), (5, Some(0x395980), 6), (5, None, 5)]
    );
}

#[test]
fn a_load_is_seen_whole_and_at_either_edge() {
    let load = [0x65, 0x48, 0x8B, 0x14, 0x25, 0x58, 0, 0, 0];
    assert!(touches_a_load(&load));
    assert!(touches_a_load(&[&[0x56, 0x57][..], &load, &[0x90]].concat()));
    assert!(touches_a_load(&[0x56, 0x57, 0x53, 0x65, 0x48]), "ends inside one");
    assert!(touches_a_load(&[0x25, 0x58, 0, 0, 0, 0x90]), "begins inside one");
    assert!(!touches_a_load(&[0, 0, 0, 0x56, 0x57, 0x65]));
    assert!(!touches_a_load(&[0x65, 0x48, 0x8B, 0x14, 0x25, 0x60, 0, 0, 0]), "another field");
}

/// Fails for a new table that holds such a load: have its check ask
/// `xiaohu_loader::title_code_matches`, then name its file above.
#[test]
fn only_checks_that_know_the_loaders_rewrite_expect_a_load_of_the_thread_block() {
    let tables = all_tables();
    let places = tables.iter().filter(|(_, t)| t.rva.is_some()).count();
    assert!(places > 200, "only {places} tables with a place found: the sources are written otherwise now");
    let holding: Vec<_> = tables.iter().filter(|(_, t)| touches_a_load(&t.bytes)).collect();
    let files: Vec<_> = holding.iter().map(|(file, _)| file.as_str()).collect();
    let lines: Vec<_> = holding.iter().map(|(file, t)| format!("{file}:{}", t.line)).collect();
    assert_eq!(files, KNOW_THE_REWRITE, "{lines:?}");
}

/// With the title's executable (`XIAOHU_TEST_TITLE_EXE`, a path; unset or
/// another build: nothing is checked): every table that stands beside its
/// place has the bytes the hook finds there in the running game.
#[test]
fn every_table_has_the_titles_bytes_as_the_loader_leaves_them() {
    let Some(path) = std::env::var_os("XIAOHU_TEST_TITLE_EXE") else { return };
    let file = std::fs::read(&path).expect("the executable");
    if xiaohu_game::hooks::hooks(blake3::hash(&file).to_hex().as_str()).is_none() {
        return;
    }
    let mut image = mapped(&file);
    assert!(rewrite_loads(&file, &mut image) > 50_000);
    let mut other = Vec::new();
    for (name, table) in all_tables() {
        let Some(rva) = table.rva else { continue };
        let same = image.get(rva..rva + table.bytes.len()).is_some_and(|found| {
            if KNOW_THE_REWRITE.contains(&name.as_str()) {
                xiaohu_loader::title_code_matches(found, &table.bytes)
            } else {
                found == table.bytes.as_slice()
            }
        });
        if !same {
            other.push(format!("{name}:{} title+{rva:#x}", table.line));
        }
    }
    assert_eq!(other, Vec::<String>::new());
}

fn u16_at(file: &[u8], at: usize) -> usize {
    u16::from_le_bytes([file[at], file[at + 1]]) as usize
}

fn u32_at(file: &[u8], at: usize) -> usize {
    u32::from_le_bytes(file[at..at + 4].try_into().unwrap()) as usize
}

/// The offsets of a PE file's section headers.
fn section_headers(file: &[u8]) -> Vec<usize> {
    let pe = u32_at(file, 0x3C);
    let first = pe + 24 + u16_at(file, pe + 20);
    (0..u16_at(file, pe + 6)).map(|s| first + 40 * s).collect()
}

/// `file` laid out as the loader maps it, its 64-bit pointers aimed at
/// the buffer.
pub(crate) fn mapped(file: &[u8]) -> Vec<u8> {
    let optional = u32_at(file, 0x3C) + 24;
    let mut image = vec![0u8; u32_at(file, optional + 56)];
    let headers = u32_at(file, optional + 60);
    image[..headers].copy_from_slice(&file[..headers]);
    for at in section_headers(file) {
        let (va, raw) = (u32_at(file, at + 12), u32_at(file, at + 20));
        let len = u32_at(file, at + 16).min(file.len() - raw).min(image.len() - va);
        image[va..va + len].copy_from_slice(&file[raw..raw + len]);
    }
    let preferred = u64::from_le_bytes(file[optional + 24..optional + 32].try_into().unwrap());
    let delta = (image.as_ptr() as u64).wrapping_sub(preferred);
    let (relocations, size) = (u32_at(file, optional + 112 + 8 * 5), u32_at(file, optional + 112 + 8 * 5 + 4));
    let mut at = relocations;
    while at + 8 <= relocations + size {
        let page = u32_at(&image, at);
        let block = u32_at(&image, at + 4);
        if block < 8 {
            break;
        }
        for e in (at + 8..at + block).step_by(2) {
            let entry = u16_at(&image, e);
            if entry >> 12 == 10 {
                let p = page + (entry & 0xFFF);
                let value = u64::from_le_bytes(image[p..p + 8].try_into().unwrap()).wrapping_add(delta);
                image[p..p + 8].copy_from_slice(&value.to_le_bytes());
            }
        }
        at += block;
    }
    image
}

/// Rewrites the code of `image`, `file` as [`mapped`], the way the loader
/// does before any hook looks at it. Returns the loads rewritten.
pub(crate) fn rewrite_loads(file: &[u8], image: &mut [u8]) -> usize {
    const EXECUTE: usize = 0x2000_0000;
    let mut rewritten = 0;
    for at in section_headers(file) {
        if u32_at(file, at + 36) & EXECUTE != 0 {
            let (va, len) = (u32_at(file, at + 12), u32_at(file, at + 8));
            let end = (va + len).min(image.len());
            rewritten += xiaohu_loader::rewrite_as_loaded(&mut image[va..end]);
        }
    }
    rewritten
}
