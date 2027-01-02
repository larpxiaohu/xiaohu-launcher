//! Embeds Windows `VS_VERSIONINFO` metadata into `xiaohu_native.dll` (`cdylib`) and
//! `xiaohu-native-maker.exe` (`bin`), plus the Xiaohu icon into `xiaohu-native-maker.exe`,
//! using a pure-Rust `.res` writer so no external resource compiler is needed.
use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    let dir = Path::new(&std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR")).to_owned();
    let version_file = dir.join("../../../VERSION");
    println!("cargo:rerun-if-changed={}", version_file.display());
    let version = std::fs::read_to_string(&version_file).unwrap_or_default().trim().to_owned();
    let out_dir = Path::new(&std::env::var("OUT_DIR").expect("cargo sets OUT_DIR")).to_owned();

    // `xiaohu_native.dll` (VFT_DLL = 2)
    let mut dll_res = Vec::new();
    res_entry(&mut dll_res, 0, 0, &[]);
    res_entry(
        &mut dll_res,
        16,
        1,
        &version_info(
            &version,
            2,
            "Xiaohu Native Runtime",
            "xiaohu_native",
            "xiaohu_native.dll",
        ),
    );
    let dll_path = out_dir.join("xiaohu-native-dll.res");
    write_if_changed(&dll_path, &dll_res);
    println!("cargo:rustc-link-arg-cdylib={}", dll_path.display());

    // `xiaohu-native-maker.exe` (VFT_APP = 1)
    let mut bin_res = Vec::new();
    res_entry(&mut bin_res, 0, 0, &[]);
    let ico_file = dir.join("../../../assets/xiaohu.ico");
    println!("cargo:rerun-if-changed={}", ico_file.display());
    if let Ok(ico) = std::fs::read(&ico_file) {
        append_icon(&mut bin_res, &ico);
    }
    res_entry(
        &mut bin_res,
        16,
        1,
        &version_info(
            &version,
            1,
            "Xiaohu Native Builder",
            "xiaohu-native-maker",
            "xiaohu-native-maker.exe",
        ),
    );
    let bin_path = out_dir.join("xiaohu-native-maker.res");
    write_if_changed(&bin_path, &bin_res);
    println!("cargo:rustc-link-arg-bins={}", bin_path.display());
}

fn write_if_changed(path: &Path, bytes: &[u8]) {
    if std::fs::read(path).ok().as_deref() != Some(bytes) {
        std::fs::write(path, bytes).expect("the .res is written into OUT_DIR");
    }
}

fn res_entry(out: &mut Vec<u8>, kind: u16, id: u16, data: &[u8]) {
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(32u32.to_le_bytes());
    for n in [0xFFFF, kind, 0xFFFF, id] {
        out.extend(n.to_le_bytes());
    }
    out.extend(0u32.to_le_bytes());
    out.extend(0x1030u16.to_le_bytes());
    out.extend(0x0409u16.to_le_bytes());
    out.extend([0u8; 8]);
    out.extend(data);
    out.resize(out.len().next_multiple_of(4), 0);
}

fn append_icon(res: &mut Vec<u8>, ico: &[u8]) {
    let word = |at: usize| u16::from_le_bytes([ico[at], ico[at + 1]]) as usize;
    let long = |at: usize| u32::from_le_bytes([ico[at], ico[at + 1], ico[at + 2], ico[at + 3]]) as usize;
    if ico.len() < 6 || word(0) != 0 || word(2) != 1 || ico.len() < 6 + 16 * word(4) {
        return;
    }
    let count = word(4);
    let mut group = ico[..6].to_vec();
    for i in 0..count {
        let at = 6 + 16 * i;
        let (size, offset) = (long(at + 8), long(at + 12));
        let Some(picture) = ico.get(offset..offset + size) else {
            return;
        };
        res_entry(res, 3, i as u16 + 1, picture);
        group.extend(&ico[at..at + 12]);
        group.extend((i as u16 + 1).to_le_bytes());
    }
    res_entry(res, 14, 1, &group);
}

fn version_info(version: &str, file_type: u32, desc: &str, internal: &str, original: &str) -> Vec<u8> {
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
        let sizes = [out.len(), if text { value.len() / 2 } else { value.len() }, usize::from(text)];
        for (i, n) in sizes.into_iter().enumerate() {
            out[2 * i..2 * i + 2].copy_from_slice(&(n as u16).to_le_bytes());
        }
        out
    }
    let mut parts = version.split(['.', '-']).map(|n| n.parse::<u32>().unwrap_or(0));
    let [a, b, c] = std::array::from_fn(|_| parts.next().unwrap_or(0));
    let number = [a << 16 | b, c << 16];
    let fixed: Vec<u8> = [0xFEEF_04BD, 0x0001_0000, number[0], number[1], number[0], number[1], 0x3F, 0, 0x0004_0004, file_type, 0, 0, 0]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    let says = [
        ("CompanyName", "Xiaohu Contributors"),
        ("FileDescription", desc),
        ("FileVersion", version),
        ("InternalName", internal),
        ("LegalCopyright", "GPL-3.0; who made what is in NOTICE.md"),
        ("OriginalFilename", original),
        ("ProductName", "Xiaohu"),
        ("ProductVersion", version),
    ];
    let wide = |text: &str| text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
    let strings: Vec<_> = says.iter().map(|(name, text)| block(name, true, &wide(text), &[])).collect();
    let table = block("StringFileInfo", true, &[], &[block("040904b0", true, &[], &strings)]);
    let language = block("VarFileInfo", true, &[], &[block("Translation", false, &[0x09, 0x04, 0xb0, 0x04], &[])]);
    block("VS_VERSION_INFO", false, &fixed, &[table, language])
}
