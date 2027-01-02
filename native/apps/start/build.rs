//! Exports the two data symbols by which Windows' Direct3D 12 picks the Agility SDK's runtime (`src/agility.rs`), and puts our icon into the program
//! (`assets/xiaohu.ico` of the repository) and what Windows shows as its details (the version is the repository's `VERSION`), as a compiled resource
//! written here, so no resource compiler is needed.
//!
//! The commit in the program's first line is `XIAOHU_NATIVE_COMMIT`, which the build script sets; nothing asks git here.
use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=XIAOHU_NATIVE_COMMIT");
    println!("cargo:rerun-if-env-changed=XIAOHU_NATIVE_BUILD");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    icon();
    println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKVersion,DATA");
    println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKPath,DATA");
    // The wish for the fast card of a laptop (`src/agility.rs`).
    println!("cargo:rustc-link-arg-bins=/EXPORT:NvOptimusEnablement,DATA");
    println!("cargo:rustc-link-arg-bins=/EXPORT:AmdPowerXpressRequestHighPerformance,DATA");
    // Libraries Windows loads before this program runs come from Windows' folder alone: a mod's `dxgi.dll` beside it is made for the game.
    // (LOAD_LIBRARY_SEARCH_SYSTEM32.)
    println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    // Windows reads `D3D12SDKVersion` when `d3d12.dll` is loaded: on its first use, after `agility::choose` set it.
    println!("cargo:rustc-link-arg-bins=/DELAYLOAD:d3d12.dll");
    println!("cargo:rustc-link-arg-bins=delayimp.lib");
}

/// What Windows shows in the program's properties, as a `VS_VERSIONINFO`: blocks of a name, a value and more blocks, each at a multiple of four bytes.
fn details() -> Vec<u8> {
    fn block(name: &str, text: bool, value: &[u8], inner: &[Vec<u8>]) -> Vec<u8> {
        let mut out = vec![0; 6];
        let fill = |out: &mut Vec<u8>| out.resize(out.len().next_multiple_of(4), 0);
        out.extend(name.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
        fill(&mut out);
        out.extend(value);
        for one in inner {
            fill(&mut out);
            out.extend(one);
        }
        // (Words are counted in letters, everything else in bytes.)
        let sizes = [out.len(), if text { value.len() / 2 } else { value.len() }, usize::from(text)];
        for (i, n) in sizes.into_iter().enumerate() {
            out[2 * i..2 * i + 2].copy_from_slice(&(n as u16).to_le_bytes());
        }
        out
    }
    let file = Path::new(&std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR")).join("../../../VERSION");
    println!("cargo:rerun-if-changed={}", file.display());
    let version = std::fs::read_to_string(file).unwrap_or_default().trim().to_owned();
    let mut parts = version.split(['.', '-']).map(|n| n.parse::<u32>().unwrap_or(0));
    let [a, b, c] = std::array::from_fn(|_| parts.next().unwrap_or(0));
    let number = [a << 16 | b, c << 16];
    // VS_FIXEDFILEINFO: its mark and version, the file's and the product's version, no flags, for 32-bit Windows and later, a program.
    let fixed: Vec<u8> = [0xFEEF_04BD, 0x0001_0000, number[0], number[1], number[0], number[1], 0x3F, 0, 0x0004_0004, 1, 0, 0, 0].into_iter().flat_map(u32::to_le_bytes).collect();
    let says = [
        ("CompanyName", "Xiaohu Contributors"),
        ("FileDescription", "Xiaohu Native (beta)"),
        ("FileVersion", version.as_str()),
        ("InternalName", "xiaohu-native"),
        ("LegalCopyright", "GPL-3.0; who made what is in NOTICE.md"),
        ("OriginalFilename", "xiaohu-native.exe"),
        ("ProductName", "Xiaohu"),
        ("ProductVersion", version.as_str()),
    ];
    let wide = |text: &str| text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
    let strings: Vec<_> = says.iter().map(|(name, text)| block(name, true, &wide(text), &[])).collect();
    // (English, in Unicode.)
    let table = block("StringFileInfo", true, &[], &[block("040904b0", true, &[], &strings)]);
    let language = block("VarFileInfo", true, &[], &[block("Translation", false, &[0x09, 0x04, 0xb0, 0x04], &[])]);
    block("VS_VERSION_INFO", false, &fixed, &[table, language])
}

/// Writes the icon as a `.res` (an empty first entry, each picture as RT_ICON, then the RT_GROUP_ICON that lists them, then the details) and hands it to the linker.
fn icon() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR");
    let file = Path::new(&dir).join("../../../assets/xiaohu.ico");
    println!("cargo:rerun-if-changed={}", file.display());
    let Ok(ico) = std::fs::read(&file) else { return };
    let word = |at: usize| u16::from_le_bytes([ico[at], ico[at + 1]]) as usize;
    let long = |at: usize| u32::from_le_bytes([ico[at], ico[at + 1], ico[at + 2], ico[at + 3]]) as usize;
    if ico.len() < 6 || word(0) != 0 || word(2) != 1 || ico.len() < 6 + 16 * word(4) {
        println!("cargo:warning=xiaohu.ico is not an icon file: no icon");
        return;
    }
    fn entry(out: &mut Vec<u8>, kind: u16, id: u16, data: &[u8]) {
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(32u32.to_le_bytes());
        for n in [0xFFFF, kind, 0xFFFF, id] {
            out.extend(n.to_le_bytes());
        }
        out.extend(0u32.to_le_bytes()); // data version
        out.extend(0x1030u16.to_le_bytes()); // moveable, pure, discardable
        out.extend(0x0409u16.to_le_bytes()); // language
        out.extend([0u8; 8]); // version, characteristics
        out.extend(data);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
    }
    let mut res = Vec::new();
    entry(&mut res, 0, 0, &[]);
    let count = word(4);
    let mut group = ico[..6].to_vec();
    for i in 0..count {
        let at = 6 + 16 * i;
        let (size, offset) = (long(at + 8), long(at + 12));
        let Some(picture) = ico.get(offset..offset + size) else {
            println!("cargo:warning=xiaohu.ico is cut short: no icon");
            return;
        };
        entry(&mut res, 3, i as u16 + 1, picture);
        group.extend(&ico[at..at + 12]);
        group.extend((i as u16 + 1).to_le_bytes());
    }
    entry(&mut res, 14, 1, &group);
    entry(&mut res, 16, 1, &details());
    let out = Path::new(&std::env::var("OUT_DIR").expect("cargo sets OUT_DIR")).join("xiaohu-native-icon.res");
    std::fs::write(&out, res).expect("the .res is written into OUT_DIR");
    println!("cargo:rustc-link-arg-bins={}", out.display());
}
