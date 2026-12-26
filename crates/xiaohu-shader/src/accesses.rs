//! What each program of the title reads and writes, and through which view: a list for tools that
//! plan the frame outside the game (test builds only; nothing of the layer uses it).
//!
//! `XIAOHU_ACCESS_IN=<file holding shader containers> XIAOHU_ACCESS_OUT=<file.tsv>
//! cargo test --release -p xiaohu-shader --lib -- --ignored lists_the_accesses_of_a_shader_file`
//!
//! One line a program and place: hash, stage, `R` / `W` / `A` (atomic: both), where the view
//! comes from, whether the place is computed as the program runs, the instructions. A place is
//! `s<root slot>+<dword>` (a table's entry, as the frame listing names it), `heap+<index>` (the
//! view heap, slot counted from the program's own base), `root<slot>` (memory at a root
//! descriptor's address), `memory` (title memory at an address the program computes) or `code`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use crate::native::{NativeProgram, RootType};
use crate::resource::{self, Address, Role, Source};
use crate::{Container, FourCC, structure};

fn mode(name: &str) -> &'static str {
    if name.contains("atomic") {
        "A"
    } else if name.contains("store") {
        "W"
    } else {
        "R"
    }
}

/// The place `a` names, `extra` bytes on.
fn place(p: &NativeProgram, a: &Address, extra: u32) -> String {
    if a.param == resource::CODE {
        return "code".to_owned();
    }
    let Some(l) = p.layout.get(a.param) else { return "memory".to_owned() };
    let at = a.offset.wrapping_add(extra);
    match l.root {
        // (Counted from the table's start, not from the parameter's range in it.)
        RootType::Table => format!("s{}+{}", l.slot, at / 4),
        RootType::ResourceHeap => format!("heap+{}", at / 32),
        RootType::SamplerHeap => format!("samplers+{}", at / 16),
        RootType::Descriptor => format!("root{}", l.slot),
        _ => format!("{:?}{}", l.root, l.slot),
    }
}

type Rows = BTreeMap<(&'static str, String, bool), BTreeSet<&'static str>>;

fn accesses(p: &NativeProgram) -> Result<Rows, String> {
    let program = crate::spill::build(p).map_err(|e| e.to_string())?;
    let structured = structure::structure(&program);
    let r = resource::track(&program, &p.layout, p.stage, structured.as_ref().ok()).map_err(|e| e.to_string())?;
    let name = |(block, at): resource::Site| program.blocks[block].insts[at].name();
    let mut rows = Rows::new();
    for d in r.descriptors.iter().filter(|d| d.role == Role::Resource) {
        for leaf in d.source.leaves() {
            let (at, computed) = match leaf {
                Source::Loaded { load, first } | Source::Fetched { load, first } => {
                    match r.scalar.iter().find(|s| s.0 == *load) {
                        Some((_, a)) => (place(p, a, u32::from(*first) * 4), a.dynamic.is_some()),
                        None => ("unknown".to_owned(), true),
                    }
                }
                Source::Built { address, .. } => (place(p, address, 0), address.dynamic.is_some()),
                Source::Constant(_) => continue,
                _ => ("unknown".to_owned(), true),
            };
            rows.entry((mode(name(d.site)), at, computed)).or_default().insert(name(d.site));
        }
    }
    // Memory by address: a root descriptor's or one the program computes. (Loads from a table or
    // a heap are of the descriptors themselves, named above.)
    for (site, a) in &r.scalar {
        let direct = p.layout.get(a.param).map(|l| l.root);
        if a.param == resource::MEMORY || direct == Some(RootType::Descriptor) {
            rows.entry((mode(name(*site)), place(p, a, 0), a.dynamic.is_some())).or_default().insert(name(*site));
        }
    }
    if !r.bvh.is_empty() {
        rows.entry(("R", "structure".to_owned(), false)).or_default().insert("image_bvh");
    }
    Ok(rows)
}

fn list(bytes: &[u8]) -> (String, [usize; 3]) {
    let mut out = String::from("hash\tstage\tmode\tplace\tcomputed\tinstructions\n");
    let (mut seen, mut count, mut at) = (BTreeSet::new(), [0usize; 3], 0);
    while let Some(next) = bytes[at..].windows(4).position(|w| w == b"DXBC") {
        at += next;
        let size = bytes.get(at + 24..at + 28).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap())) as usize;
        let Some(container) = (32..8 << 20).contains(&size).then(|| bytes.get(at..at + size)).flatten() else {
            at += 4;
            continue;
        };
        at += size;
        let hash = &blake3::hash(container).to_hex()[..16];
        if !seen.insert(hash.to_owned()) {
            continue;
        }
        count[0] += 1;
        let Ok(c) = Container::parse(container) else { continue };
        let Some(part) = c.part(FourCC::DXIL) else { continue };
        for p in crate::native::native_programs(part.data).unwrap_or_default() {
            match std::panic::catch_unwind(|| accesses(&p)).unwrap_or_else(|_| Err("panic".to_owned())) {
                Ok(rows) => {
                    count[1] += 1;
                    for ((mode, place, computed), names) in rows {
                        let names: Vec<&str> = names.into_iter().collect();
                        let _ = writeln!(out, "{hash}\t{:?}\t{mode}\t{place}\t{}\t{}", p.stage, u8::from(computed), names.join(","));
                    }
                }
                Err(why) => {
                    count[2] += 1;
                    let _ = writeln!(out, "{hash}\t{:?}\t?\tunknown\t1\t{}", p.stage, why.replace(['\t', '\n'], " "));
                }
            }
        }
    }
    (out, count)
}

#[test]
#[ignore = "a tool: reads the shader file XIAOHU_ACCESS_IN names"]
fn lists_the_accesses_of_a_shader_file() {
    let from = std::env::var("XIAOHU_ACCESS_IN").expect("XIAOHU_ACCESS_IN");
    let to = std::env::var("XIAOHU_ACCESS_OUT").expect("XIAOHU_ACCESS_OUT");
    let (text, [containers, programs, failed]) = list(&std::fs::read(from).expect("the shader file"));
    std::fs::write(to, text).expect("the list");
    println!("containers {containers}, programs {programs}, not traced {failed}");
    assert!(programs > 0);
}

#[test]
fn a_file_without_shaders_lists_nothing() {
    let (text, count) = list(b"no shaders, DXBC and nothing behind it");
    assert_eq!((text.lines().count(), count), (1, [0, 0, 0]));
}
