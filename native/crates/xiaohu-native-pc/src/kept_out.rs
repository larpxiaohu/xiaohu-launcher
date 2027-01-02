//! What this program does not do, and must not come to do again when later work is taken in: the network, the driver's settings, ways round the checks of
//! others, add-ons that were not bought.
//!
//! One thing that stood here has changed by the owner's wish (29 December 2026): libraries of others come in where the player has switched them on, and by
//! one way, `mods.rs`. Classic's loader, which takes whatever lies in its folders until somebody says no, stays out.
//!
//! Two looks: at what this very program asks Windows for (its imports), and at the words of its sources.
use std::path::{Path, PathBuf};

use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;

/// The libraries this program names in its imports, in small letters, each with what it takes from there (`#7`: by its number).
fn imports() -> Vec<(String, Vec<String>)> {
    // SAFETY: this program as Windows laid it into memory: its headers and tables are whole and stay.
    unsafe {
        let base = GetModuleHandleW(std::ptr::null()) as usize;
        let word = |at: usize| ((base + at) as *const u32).read_unaligned() as usize;
        let text = |at: usize| std::ffi::CStr::from_ptr((base + at) as *const _).to_string_lossy().into_owned();
        let headers = word(0x3c);
        // (The second of the directories, in a header for 64 bits.)
        let mut at = word(headers + 24 + 112 + 8);
        let mut all = Vec::new();
        while at != 0 && word(at + 12) != 0 {
            let mut names = word(at);
            let mut taken = Vec::new();
            loop {
                let name = ((base + names) as *const u64).read_unaligned();
                match name {
                    0 => break,
                    _ if name >> 63 != 0 => taken.push(format!("#{}", name & 0xffff)),
                    _ => taken.push(text(name as usize + 2)),
                }
                names += 8;
            }
            all.push((text(word(at + 12)).to_ascii_lowercase(), taken));
            at += 20;
        }
        all
    }
}

#[test]
fn it_has_no_function_of_the_network() {
    let all = imports();
    assert!(all.iter().any(|(library, taken)| library == "kernel32.dll" && taken.len() > 10), "the imports were not read: {all:?}");
    for library in ["winhttp.dll", "wininet.dll", "urlmon.dll", "webio.dll", "httpapi.dll", "dnsapi.dll", "iphlpapi.dll", "mswsock.dll"] {
        assert!(all.iter().all(|(name, _)| name != library), "{library} is asked for");
    }
    // (`system/network.rs` hands the game these, none of which sends anything, and answers for all the others itself.)
    let harmless = ["WSAStartup", "WSAGetLastError", "WSASetLastError", "__WSAFDIsSet", "getaddrinfo", "freeaddrinfo", "gethostname", "htons", "inet_addr"];
    // (The same by their numbers.)
    let numbers = ["#9", "#11", "#57", "#111", "#112", "#115", "#151"];
    for taken in all.iter().filter(|(name, _)| name == "ws2_32.dll").flat_map(|(_, taken)| taken) {
        assert!(harmless.contains(&&**taken) || numbers.contains(&&**taken), "ws2_32.dll: {taken}");
    }
}

/// Every source of the program, tests too.
fn sources() -> Vec<PathBuf> {
    fn into(folder: &Path, all: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(folder).unwrap_or_else(|e| panic!("{}: {e}", folder.display())) {
            let path = entry.unwrap().path();
            if path.is_dir() {
                if path.file_name().is_some_and(|name| name != "target") {
                    into(&path, all);
                }
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                all.push(path);
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut all = Vec::new();
    for folder in ["crates", "apps"] {
        into(&root.join(folder), &mut all);
    }
    all
}

#[test]
fn its_sources_have_none_of_what_was_cut() {
    // (In two parts each, so that this file is not one of those it finds.)
    let cut = [
        // The network.
        ("Tcp", "Stream"),
        ("Tcp", "Listener"),
        ("Udp", "Socket"),
        ("WSA", "Socket"),
        ("Internet", "Open"),
        ("URLDownload", "ToFile"),
        ("curl", ".exe"),
        // Writing the driver's settings: its functions for a setting, for saving, for a new profile and a new program.
        ("0x577d", "_d202"),
        ("0xfcbc", "_7e14"),
        ("0xcc17", "_6068"),
        ("0x4347", "_a9de"),
        // Asking for an administrator.
        ("\"run", "as\""),
        // Past NVIDIA's checks.
        ("MFG_", "UNLOCKER"),
        ("mfg_", "unlocker"),
        ("neural_", "direct"),
        ("DLSS5_", "DIRECT"),
        // Another program that drives this one, and writes into the game's memory.
        ("bench_", "remote"),
        ("bench-", "remote"),
        ("REMOTE_", "PATCH"),
        // Classic's loader of libraries of others, which is on by itself (what `mods.rs` loads is not), and another name for the program meanwhile.
        ("load_", "mods"),
        ("HOST_", "NAME"),
        // The trainer: options that change how the game plays.
        ("mod ", "trainer"),
        ("trainer", "::"),
        // Beginning a program that downloads.
        ("get-", "fsr"),
        ("get-", "xess"),
        // Folders of other projects, and the old one beside the program.
        ("nvidia-", "sdk"),
        // Add-ons nobody asked the store about.
        ("DLC_", "OWNED"),
        ("dlc_", "owned"),
        ("EVERY_", "ADD_ON"),
    ]
    .map(|(a, b)| [a, b].concat());
    // (The folder where the player's own download of NVIDIA's files lies is looked for by its name there; only signed files count.)
    let may = |file: &Path, word: &str| file.ends_with("render/nvidia_files.rs") && word == ["nvidia-", "sdk"].concat();
    let all = sources();
    assert!(all.len() > 100, "only {} sources were found", all.len());
    let mut found = Vec::new();
    for file in &all {
        let text = std::fs::read_to_string(file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        found.extend(cut.iter().filter(|word| text.contains(&***word) && !may(file, word)).map(|word| format!("{}: {word}", file.display())));
    }
    assert!(found.is_empty(), "{found:#?}");
}

/// Libraries of others are loaded in one place, by one call, which only takes whole paths and searches nowhere but beside them and in Windows' folder.
#[test]
fn mods_come_in_by_one_way() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let of = |name: &str| std::fs::read_to_string(here.join(name)).unwrap();
    let call = ["LoadLibrary", "ExW("].concat();
    assert_eq!([of("mods.rs").matches(&call).count(), of("vise.rs").matches(&call).count()], [1, 0]);
    assert!(!of("mods.rs").contains(&["SEARCH_", "APPLICATION_DIR"].concat()));
    // (What a library has hooked would lead nowhere.)
    assert!(!of("mods.rs").contains(&["Free", "Library"].concat()));
}

/// The licence of the sources asks for it: what is given out compiled has its source here.
#[test]
fn every_program_that_comes_compiled_has_its_source() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let (programs, replaced) = (here.join("shaders/programs"), here.join("../../shaders/replace"));
    let mut looked_at = 0;
    for entry in std::fs::read_dir(&programs).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        let Some(name) = name.strip_suffix(".dxil") else { continue };
        let stem = name.trim_end_matches(".tabled");
        let has_source = ["compute", "mesh", "pixel"].iter().any(|stage| {
            let source = format!("{stem}.{stage}.hlsl");
            programs.join(&source).is_file() || replaced.join(&source).is_file()
        });
        assert!(has_source, "{name}.dxil: there is no {stem}.compute/mesh/pixel.hlsl");
        looked_at += 1;
    }
    assert!(looked_at >= 13, "only {looked_at}");
    // Those of our own: several come of one source, whose name they begin with.
    let own = here.join("shaders");
    let names = |end: &str| -> Vec<String> {
        let all = std::fs::read_dir(&own).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap());
        all.filter_map(|name| name.strip_suffix(end).map(str::to_owned)).collect()
    };
    let (made, sources) = (names(".dxil"), names(".hlsl"));
    assert!(made.len() >= 80, "only {}", made.len());
    let without: Vec<_> = made.iter().filter(|name| !sources.iter().any(|source| name.starts_with(source.as_str()))).collect();
    assert!(without.is_empty(), "{without:?}");
}
