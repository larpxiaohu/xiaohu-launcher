//! Exports the two data symbols the D3D12 loader reads to pick the Agility
//! SDK's runtime and the two that laptops' drivers read (`src/agility.rs`), and compiles the replacement shaders
//! (`shaders/replace/`) into `target/shader-replace/` using `dxc` (with
//! `-Qstrip_reflect` and defensive `-Qstrip_debug`). Reruns when any shader
//! source/include/sidecar, the resolved `dxc` binary (resolved via `DXC`,
//! Windows Kits, or `PATH`/`PATHEXT` in `build_support/dxc_path.rs`), or the
//! output folder changes, and rebuilds outputs older than the source,
//! includes, or `dxc`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

/// The commit the program is built from, for the first line of its log
/// (`src/header.rs`): `XIAOHU_COMMIT` where the build sets it (a source
/// archive has no repository), else what git says of the checkout, with
/// `-dirty` when tracked files differ from it. "unknown" without either.
fn source_commit() {
    println!("cargo:rerun-if-env-changed=XIAOHU_COMMIT");
    println!("cargo:rerun-if-env-changed=XIAOHU_BUILD");
    let git = |args: &[&str]| -> Option<String> {
        let out = Command::new("git").args(args).output().ok()?;
        let text = String::from_utf8(out.stdout).ok()?;
        (out.status.success() && !text.trim().is_empty()).then(|| text.trim().to_owned())
    };
    // A commit or a checkout moves HEAD's log (a linked worktree has its own).
    for file in ["HEAD", "logs/HEAD"] {
        if let Some(path) = git(&["rev-parse", "--git-path", file]) {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    let commit = std::env::var("XIAOHU_COMMIT").ok().filter(|c| !c.trim().is_empty()).or_else(|| {
        let commit = git(&["rev-parse", "--short=12", "HEAD"])?;
        let dirty = Command::new("git").args(["diff", "--quiet", "HEAD"]).status().is_ok_and(|s| !s.success());
        Some(if dirty { format!("{commit}-dirty") } else { commit })
    });
    let commit = commit.unwrap_or_else(|| "unknown".to_owned());
    let commit: String = commit.trim().chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_')).collect();
    println!("cargo:rustc-env=XIAOHU_COMMIT_BUILT={commit}");
}

#[path = "build_support/shader_sources.rs"]
mod shader_sources;
#[path = "build_support/dxc_path.rs"]
mod dxc_path;
use shader_sources::source_files;
#[path = "build_support/wide_loads.rs"]
mod wide_loads;
#[cfg(windows)]
#[path = "build_support/dxc_assembler.rs"]
mod dxc_assembler;
#[path = "build_support/pgo.rs"]
mod pgo;

fn main() {
    println!("cargo:rustc-check-cfg=cfg(xiaohu_pgo_generate)");
    println!("cargo:rerun-if-env-changed=CARGO_ENCODED_RUSTFLAGS");
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").ok();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").ok();
    let flags = std::env::var("CARGO_ENCODED_RUSTFLAGS").ok();
    if pgo::training_hook(target_os.as_deref(), target_env.as_deref(), flags.as_deref()) {
        println!("cargo:rustc-cfg=xiaohu_pgo_generate");
    }
    println!("cargo:rerun-if-changed=build.rs");
    source_commit();
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rerun-if-changed=src/mod_clock.c");
        cc::Build::new().file("src/mod_clock.c").compile("mod_clock");
        println!("cargo:rustc-link-arg-bins=/EXPORT:xiaohu_on_present_v2");
        println!("cargo:rustc-link-arg-bins=/EXPORT:xiaohu_picture_pass_v1");
        println!("cargo:rustc-link-arg-bins=/EXPORT:xiaohu_local_recording_epoch_v1");
        println!("cargo:rustc-link-arg-bins=/EXPORT:xiaohu_scene_shown_serial_v1");
        println!("cargo:rustc-link-arg-bins=/EXPORT:xiaohu_frozen_step_v1");
        println!("cargo:rustc-link-arg-bins=/EXPORT:xiaohu_frozen_hold_v1");
        println!("cargo:rustc-link-arg-bins=/EXPORT:xiaohu_get_mod_api");
        println!("cargo:rustc-link-arg-bins=/EXPORT:xiaohu_set_worker_clock");
        println!("cargo:rustc-link-arg-bins=/EXPORT:xiaohu_report_mod_callback_panic");
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKVersion,DATA");
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKPath,DATA");
        // Read by the drivers of laptops with two graphics chips (`src/agility.rs`).
        println!("cargo:rustc-link-arg-bins=/EXPORT:NvOptimusEnablement,DATA");
        println!("cargo:rustc-link-arg-bins=/EXPORT:AmdPowerXpressRequestHighPerformance,DATA");
        // Windows reads `D3D12SDKVersion` when `d3d12.dll` is loaded: on
        // its first use, after `agility::choose` set it in `main`.
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:d3d12.dll");
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
        embed_icon();
    }
    replacements();
}

/// Embeds `assets/xiaohu.ico` (resource ID `1`, the executable's primary icon)
/// and a `VS_VERSIONINFO` resource into `victory.exe` via a pure-Rust `.res`
/// writer (no `rc.exe` dependency).
fn embed_icon() {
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
    fn version_info(version: &str) -> Vec<u8> {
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
        let fixed: Vec<u8> = [0xFEEF_04BD, 0x0001_0000, number[0], number[1], number[0], number[1], 0x3F, 0, 0x0004_0004, 1, 0, 0, 0]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        let says = [
            ("CompanyName", "Xiaohu Contributors"),
            ("FileDescription", "Xiaohu Classic Compatibility Layer"),
            ("FileVersion", version),
            ("InternalName", "victory"),
            ("LegalCopyright", "GPL-3.0-or-later; see CREDITS.md"),
            ("OriginalFilename", "victory.exe"),
            ("ProductName", "Xiaohu"),
            ("ProductVersion", version),
        ];
        let wide = |text: &str| text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
        let strings: Vec<_> = says.iter().map(|(name, text)| block(name, true, &wide(text), &[])).collect();
        let table = block("StringFileInfo", true, &[], &[block("040904b0", true, &[], &strings)]);
        let language = block("VarFileInfo", true, &[], &[block("Translation", false, &[0x09, 0x04, 0xb0, 0x04], &[])]);
        block("VS_VERSION_INFO", false, &fixed, &[table, language])
    }

    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let ico_path = repo.join("assets").join("xiaohu.ico");
    let ver_path = repo.join("VERSION");
    println!("cargo:rerun-if-changed={}", ico_path.display());
    println!("cargo:rerun-if-changed={}", ver_path.display());
    let version = std::fs::read_to_string(&ver_path).unwrap_or_default().trim().to_owned();

    let mut res = Vec::new();
    res_entry(&mut res, 0, 0, &[]);
    if let Ok(ico) = std::fs::read(&ico_path) {
        let word = |at: usize| u16::from_le_bytes([ico[at], ico[at + 1]]) as usize;
        let long = |at: usize| u32::from_le_bytes([ico[at], ico[at + 1], ico[at + 2], ico[at + 3]]) as usize;
        if ico.len() >= 6 && word(0) == 0 && word(2) == 1 && ico.len() >= 6 + 16 * word(4) {
            let count = word(4);
            let mut group = ico[..6].to_vec();
            let mut ok = true;
            for i in 0..count {
                let at = 6 + 16 * i;
                let (size, offset) = (long(at + 8), long(at + 12));
                if let Some(picture) = ico.get(offset..offset + size) {
                    res_entry(&mut res, 3, i as u16 + 1, picture);
                    group.extend(&ico[at..at + 12]);
                    group.extend((i as u16 + 1).to_le_bytes());
                } else {
                    println!("cargo:warning=icon asset {} is truncated; skipping icon", ico_path.display());
                    ok = false;
                    break;
                }
            }
            if ok {
                res_entry(&mut res, 14, 1, &group);
            }
        } else {
            println!("cargo:warning=icon asset {} is not a valid .ico file; skipping icon", ico_path.display());
        }
    } else {
        println!(
            "cargo:warning=icon asset {} not found; building victory.exe without an embedded icon",
            ico_path.display()
        );
    }
    res_entry(&mut res, 16, 1, &version_info(&version));

    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR set by cargo"));
    let res_path = out_dir.join("xiaohu_icon.res");
    shader_sources::write_if_changed(&res_path, &res)
        .unwrap_or_else(|e| panic!("{}: {e}", res_path.display()));
    println!("cargo:rustc-link-arg-bins={}", res_path.display());
}

/// A replacement's stage names and dxc's target profiles.
const STAGES: [(&str, &str); 4] = [
    ("compute", "cs_6_6"),
    ("pixel", "ps_6_6"),
    ("vertex", "vs_6_6"),
    ("mesh", "ms_6_6"),
];

/// The target profile of a file named `<16 hex>.<stage>` (without its
/// extension); `None` for any other name.
fn profile(name: &str) -> Option<&'static str> {
    let (hash, stage) = name.split_once('.')?;
    if hash.len() != 16 || !hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    STAGES.iter().find(|(s, _)| *s == stage).map(|(_, p)| *p)
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Walks `dir` and its subdirectories for the shaders' inputs: a rerun line
/// for every directory and every file the compile reads (sources, includes, and
/// the `.views`/`.interface` copies), and the newest include's modification
/// time, since every `.hlsl` output depends on any include.
fn shader_inputs(dir: &Path, newest: &mut Option<SystemTime>) {
    let inputs = shader_sources::collect_shader_inputs(dir).unwrap_or_else(|e| panic!("{e}"));
    for subdir in inputs.dirs {
        println!("cargo:rerun-if-changed={}", subdir.display());
    }
    for file in inputs.files {
        println!("cargo:rerun-if-changed={}", file.display());
    }
    for include in inputs.includes {
        *newest = (*newest).max(modified(&include));
    }
}

/// The compiler: a file's path wherever one can be told, so that it is
/// watched (`replacements`) and the file watched is the file run.
fn dxc() -> PathBuf {
    let named = std::env::var_os("DXC").filter(|d| !d.is_empty());
    if let Some(named) = &named
        && !dxc_path::is_bare(named)
    {
        return named.into();
    }
    if cfg!(windows) && named.is_none() {
        let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
        let mut found: Vec<PathBuf> = std::fs::read_dir(kits)
            .into_iter()
            .flatten()
            .flatten()
            .map(|version| version.path().join("x64").join("dxc.exe"))
            .filter(|exe| exe.is_file())
            .collect();
        found.sort();
        if let Some(newest) = found.pop() {
            return newest;
        }
    }
    // A bare name (`DXC=dxc`, or no `DXC` and no Windows Kits) is looked for
    // on the path here, not left to the system when dxc is started: cargo
    // watches files, so only a file found now can be watched, and a path
    // that changes gives another one.
    println!("cargo:rerun-if-env-changed=PATH");
    println!("cargo:rerun-if-env-changed=PATHEXT");
    let name = named.unwrap_or_else(|| "dxc".into());
    let path = std::env::var_os("PATH").unwrap_or_default();
    let pathext = cfg!(windows).then(|| std::env::var("PATHEXT").unwrap_or_default());
    dxc_path::on_path(&name, &path, pathext.as_deref(), Path::is_file).unwrap_or_else(|| name.into())
}

/// One file compiled; written beside the output and renamed, so a reader
/// never sees half a file, and on failure the old output stays.
fn compile(
    dxc: &Path,
    from: &Path,
    to: &Path,
    profile: &str,
    opt_flag: &str,
    heap_size: Option<u32>,
    rt_counters: bool,
    define: Option<&str>,
    words: &[String],
) -> Result<(), String> {
    let part = to.with_extension("dxil.part");
    let mut command = Command::new(dxc);
    command.args([
        "-nologo",
        "-T",
        profile,
        "-E",
        "main",
        "-HV",
        "2021",
        opt_flag,
        "-Qstrip_reflect",
        "-Qstrip_debug",
    ]);
    // A replacement whose equivalence to the title's program was proven with
    // strict IEEE float order (no reassociation) carries this line and is
    // built with `-Gis` in every variant. A `portable/` build always is: without it the DXIL lets
    // the driver take every float for a finite number, and what an NVIDIA driver makes of the
    // sources' own NaN and infinity tests says nothing about another maker's. So is a `radeon/`
    // build, but its multiply-adds stay whole (`dxil_fused`).
    let strict = matches!(define, Some(PORTABLE_DEFINE | RADEON_DEFINE))
        || std::fs::read_to_string(from).is_ok_and(|s| s.lines().any(|l| l.trim() == "// xiaohu-dxc: -Gis"));
    if strict {
        command.arg("-Gis");
    }
    if let Some(size) = heap_size {
        // No -validator-version pin: Windows SDK dxc (1.8) rejects 1.9, and
        // the DXIL it emits matches every existing replacement shader.
        command.arg(format!("-DXIAOHU_VIEW_HEAP_SIZE={size}u"));
    }
    if rt_counters {
        command.arg("-DXIAOHU_RT_COUNTERS=1");
    }
    if let Some(define) = define {
        command.arg(format!("-D{define}"));
    }
    command.args(words);
    let run = command
        .arg(from)
        .arg("-Fo")
        .arg(&part)
        .output()
        .map_err(|e| {
            format!(
                "dxc ({}) did not start: {e}; set DXC or install the Windows SDK",
                dxc.display()
            )
        })?;
    if !run.status.success() {
        let _ = std::fs::remove_file(&part);
        return Err(format!(
            "{}:\n{}",
            from.display(),
            String::from_utf8_lossy(&run.stderr)
        ));
    }
    if define == Some(RADEON_DEFINE) {
        let whole = std::fs::read(&part)
            .map_err(|e| e.to_string())
            .and_then(|file| dxil_fused::without_precise(&file))
            .and_then(|(file, _)| std::fs::write(&part, file).map_err(|e| e.to_string()));
        if let Err(e) = whole {
            let _ = std::fs::remove_file(&part);
            return Err(format!("{} for a Radeon: {e}", from.display()));
        }
    }
    std::fs::rename(&part, to).map_err(|e| format!("{}: {e}", to.display()))
}

#[path = "build_support/dxil_fused.rs"]
mod dxil_fused;

#[path = "build_support/dxc_jobs.rs"]
mod dxc_jobs;

/// How many dxc runs go at once. Large sources need no serial pass: dxc peaks
/// near 260 MB on the largest (3 MiB) source, so the default four workers
/// stay near 1 GB. Cargo's budget can lower that limit, including -j1.
fn parallel_jobs() -> usize {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    let cargo_jobs = std::env::var("NUM_JOBS").ok();
    let override_jobs = std::env::var("XIAOHU_DXC_JOBS")
        .or_else(|_| std::env::var("VICTORY_DXC_JOBS"))
        .ok();
    dxc_jobs::count(cores, cargo_jobs.as_deref(), override_jobs.as_deref())
}

/// The define of a replacement's committed-hit guarded build (`intel/`),
/// loaded on native Windows Intel and AMD GPUs (and whenever
/// `XIAOHU_COMMITTED_GUARD=1`).
const INTEL_DEFINE: &str = "XIAOHU_COMMITTED_GUARD";

/// Opt-in sidecar defines compiled into their own subfolders so default
/// replacement DXIL stays byte-identical when their switches are off.
const LOCAL_SHADOW_AVG_DEFINE: &str = "XIAOHU_LOCAL_SHADOW_AVG";
const ROAD_SAMPLE_GRAD_DEFINE: &str = "XIAOHU_ROAD_SAMPLE_GRAD";
/// The define of a replacement's build with an end for every loop (`loop-bounds/`), made of every
/// source that includes [`LOOP_BOUNDS_INCLUDE`]. Loaded only with `XIAOHU_REPLACE_LOOP_BOUNDS=1`.
const LOOP_BOUNDS_DEFINE: &str = "XIAOHU_LOOP_BOUNDS";
const LOOP_BOUNDS_INCLUDE: &str = "loop_bounds.hlsli";
/// The define of a foliage replacement's build with less work one behind the other (`short-wind/`),
/// made of every source that includes [`SHORT_WIND_INCLUDE`]. Loaded only with
/// `XIAOHU_FOLIAGE_SHORT_WIND=1`.
const SHORT_WIND_DEFINE: &str = "XIAOHU_SHORT_WIND";
const SHORT_WIND_INCLUDE: &str = "short_wind.hlsli";
/// The defines of the builds of the indirect light's temporal resolve with a longer memory
/// (`gi-hold-metal/`, `gi-hold-all/`), made of every source that includes [`GI_HOLD_INCLUDE`]. Loaded
/// only with `XIAOHU_GI_HOLD`.
const GI_HOLD_DEFINES: [(&str, &str); 2] =
    [("gi-hold-metal", "XIAOHU_GI_HOLD=1"), ("gi-hold-all", "XIAOHU_GI_HOLD=2")];
const GI_HOLD_INCLUDE: &str = "\"gi_hold.hlsli\"";
/// The defines of the builds of the ray-traced lamp shadows with the light where the lighting reads it:
/// `linear-atlas/`, and for the cards of `intel/` `intel/linear-atlas/`. Made of every source that
/// includes [`LINEAR_ATLAS_INCLUDE`]; loaded only while all of them are there.
const LINEAR_ATLAS_DEFINE: &str = "XIAOHU_LINEAR_SHADOW_ATLAS=1";
const LINEAR_ATLAS_GUARDED_DEFINE: &str = "XIAOHU_LINEAR_SHADOW_ATLAS=2";
const LINEAR_ATLAS_INCLUDE: &str = "\"linear_shadow_atlas.hlsli\"";
/// The define of a mesh replacement's build with a shorter chain of reads (`short-chain/`), made of
/// every source that names it. Loaded only with `XIAOHU_REPLACE_SHORT_CHAIN`.
const SHORT_CHAIN_DEFINE: &str = "XIAOHU_SHORT_CHAIN";

/// The define of a mesh replacement's build whose groups vote whether anything of them can be on the
/// picture (`group-vote/`), made of every source that includes [`GROUP_VOTE_INCLUDE`]. Loaded only
/// with `XIAOHU_GROUP_VOTE=1`.
const GROUP_VOTE_DEFINE: &str = "XIAOHU_GROUP_VOTE";
const GROUP_VOTE_INCLUDE: &str = "\"group_vote.hlsli\"";
/// The defines of the builds of a mesh and pixel program that send a colour as halves between them
/// (`pair-halves/`, and `short-pair/` for a mesh program with the shorter chain as well), made of
/// every source that names them. Loaded only with `XIAOHU_REPLACE_PAIR_HALVES`, both or neither.
const PAIR_HALVES_DEFINE: &str = "XIAOHU_PAIR_HALVES";
const SHORT_PAIR_DEFINE: &str = "XIAOHU_SHORT_PAIR";
/// The define of a pixel replacement's build that takes halves two in a number from a translated
/// mesh program (`pair-pack/`), made of every source that names it. Loaded only with
/// `XIAOHU_PAIR_PACK`.
const PAIR_PACK_DEFINE: &str = "XIAOHU_PACKED_HALVES";
/// The define of a replacement's build for a card of another maker (`portable/`), made of every
/// source that includes [`PORTABLE_INCLUDE`]. Loaded only with `XIAOHU_REPLACE_AMD_SET` (or
/// `XIAOHU_REPLACE_NVIDIA_ONLY_ANY=1`).
const PORTABLE_DEFINE: &str = "XIAOHU_PORTABLE_FORMS";
const PORTABLE_INCLUDE: &str = "host_forms.hlsli";
/// The define of a replacement's build with a Radeon's cheaper product (`radeon/`), made of every
/// source that includes [`RADEON_INCLUDE`]. Strict, with its multiply-adds whole
/// ([`dxil_fused`]). Loaded only with `XIAOHU_AMD_FAST_FLOAT`.
const RADEON_DEFINE: &str = "XIAOHU_RADEON_FLOATS";
const RADEON_INCLUDE: &str = "\"radeon_floats.hlsli\"";

/// The defines of a replacement's build with list words (`list-words/`), made of every source with a
/// `<hash>.<stage>.words` file beside it from what that file declares (`shader_replace::Words`,
/// `shaders/replace/list_words.hlsli`). Loaded only with `XIAOHU_LIST_WORDS`.
fn word_defines(path: &Path) -> Result<Vec<String>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let (mut rows, mut zero) = (None, None);
    let (mut tables, mut words) = (String::new(), String::new());
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let bad = || format!("{}: line {} is no declaration of list words: {line}", path.display(), n + 1);
        let parts: Vec<&str> = line.split_whitespace().collect();
        let numbers: Vec<u32> =
            parts[1..].iter().map(|p| p.parse()).collect::<Result<_, _>>().map_err(|_| bad())?;
        match (parts[0], numbers.as_slice()) {
            ("rows", &[n]) => rows = Some(n),
            ("zero", &[index]) => zero = Some(index),
            ("table", &[index, table]) => tables += &format!("T({index}u,{table}u)"),
            ("word", &[index, table, entry]) => words += &format!("W({index}u,{table}u,{entry}u)"),
            _ => return Err(bad()),
        }
    }
    let rows = rows.ok_or_else(|| format!("{}: no `rows` line", path.display()))?;
    let mut defines = vec![
        format!("-DXIAOHU_LIST_WORDS={rows}u"),
        format!("-DXIAOHU_WORD_TABLES={tables}"),
        format!("-DXIAOHU_WORD_LIST={words}"),
    ];
    defines.extend(zero.map(|index: u32| format!("-DXIAOHU_WORD_ZERO={index}u")));
    Ok(defines)
}

/// The folder, beside the outputs it is made of, of the replacements' wide builds (`wide_loads`):
/// loaded as `XIAOHU_WIDE_LOADS` says, on NVIDIA cards by itself.
const WIDE_LOADS_SUBDIR: &str = "wide-loads";

/// Makes the wide build of each compiled replacement: its listing, changed by [`wide_loads::widen`],
/// assembled, validated and signed by the `dxcompiler.dll` beside `dxc`. A program that takes no raw
/// view from the heap is copied as it is.
#[cfg(windows)]
fn make_wide_builds(compiler: &Path, assembler: &Path, jobs: &[(PathBuf, PathBuf)]) {
    if jobs.is_empty() {
        return;
    }
    let one = |tools: &dxc_assembler::Assembler, from: &Path, to: &Path| -> Result<wide_loads::Changed, String> {
        let run = Command::new(compiler).arg("-dumpbin").arg(from).output().map_err(|e| format!("dxc -dumpbin: {e}"))?;
        if !run.status.success() {
            return Err(format!("dxc -dumpbin: {}", String::from_utf8_lossy(&run.stderr)));
        }
        let listing = String::from_utf8(run.stdout).map_err(|e| format!("its listing: {e}"))?;
        let (bytes, changed) = match wide_loads::widen(&listing.replace("\r\n", "\n"))? {
            Some((text, changed)) => {
                let part = to.with_extension("ll.part");
                std::fs::write(&part, text).map_err(|e| format!("{}: {e}", part.display()))?;
                let made = tools.assemble(&part);
                let _ = std::fs::remove_file(&part);
                (made?, changed)
            }
            None => (std::fs::read(from).map_err(|e| e.to_string())?, wide_loads::Changed::default()),
        };
        let part = to.with_extension("dxil.part");
        std::fs::write(&part, bytes).map_err(|e| format!("{}: {e}", part.display()))?;
        std::fs::rename(&part, to).map_err(|e| format!("{}: {e}", to.display()))?;
        Ok(changed)
    };
    for (_, to) in jobs {
        let dir = to.parent().expect("a file in a folder");
        std::fs::create_dir_all(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
    }
    let next = AtomicUsize::new(0);
    let failed = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..parallel_jobs().min(jobs.len()) {
            scope.spawn(|| {
                let tools = match dxc_assembler::Assembler::open(assembler) {
                    Ok(tools) => tools,
                    Err(e) => return failed.lock().unwrap().push(e),
                };
                while let Some((from, to)) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                    match one(&tools, from, to) {
                        // (in the build's own output, not on the screen)
                        Ok(c) => eprintln!("wide build {}: {} views, {} loads", to.display(), c.views, c.loads),
                        Err(e) => failed.lock().unwrap().push(format!("{}: {e}", from.display())),
                    }
                }
            });
        }
    });
    let failed = failed.into_inner().unwrap();
    assert!(failed.is_empty(), "wide builds of the replacement shaders:\n{}", failed.join("\n"));
}

#[cfg(not(windows))]
fn make_wide_builds(_: &Path, _: &Path, _: &[(PathBuf, PathBuf)]) {}

fn replacements() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let shaders = repo.join("shaders");
    let sources = shaders.join("replace");
    let candidate_sources = shaders.join("replace-candidates");
    let nvidia_small_sources = sources.join("nvidia-small");
    let nvidia_structured_sources = sources.join("nvidia-structured");
    let out = repo.join("target").join("shader-replace");
    let candidates_out = out.join("candidates");
    let wide_candidates_out = candidates_out.join("heap-2097152");
    let nvidia_od_out = out.join("nvidia-od");
    let nvidia_small_out = out.join("nvidia-small");
    let nvidia_structured_out = out.join("nvidia-structured");
    let rt_counters_out = out.join("rt-counters");
    let local_shadow_avg_out = out.join("local-shadow-avg");
    let road_sample_grad_out = out.join("road-sample-grad");
    let loop_bounds_out = out.join("loop-bounds");
    let short_wind_out = out.join("short-wind");
    let short_chain_out = out.join("short-chain");
    let group_vote_out = out.join("group-vote");
    let pair_halves_out = out.join("pair-halves");
    let short_pair_out = out.join("short-pair");
    let pair_pack_out = out.join("pair-pack");
    let portable_out = out.join("portable");
    let list_words_out = out.join("list-words");
    let intel_out = out.join("intel");
    let wide_intel_out = intel_out.join("heap-2097152");
    let wide_out = out.join("heap-2097152");
    let wide_nvidia_od_out = wide_out.join("nvidia-od");
    let wide_nvidia_small_out = wide_out.join("nvidia-small");
    let wide_nvidia_structured_out = wide_out.join("nvidia-structured");
    let wide_rt_counters_out = wide_out.join("rt-counters");
    let wide_local_shadow_avg_out = wide_out.join("local-shadow-avg");
    let wide_road_sample_grad_out = wide_out.join("road-sample-grad");
    let wide_loop_bounds_out = wide_out.join("loop-bounds");
    let wide_short_wind_out = wide_out.join("short-wind");
    let wide_short_chain_out = wide_out.join("short-chain");
    let wide_group_vote_out = wide_out.join("group-vote");
    let wide_pair_halves_out = wide_out.join("pair-halves");
    let wide_short_pair_out = wide_out.join("short-pair");
    let wide_pair_pack_out = wide_out.join("pair-pack");
    let wide_portable_out = wide_out.join("portable");
    let wide_list_words_out = wide_out.join("list-words");
    println!("cargo:rerun-if-changed={}", shaders.display());
    println!("cargo:rerun-if-changed={}", candidate_sources.display());
    println!("cargo:rerun-if-changed={}", nvidia_small_sources.display());
    println!("cargo:rerun-if-changed={}", nvidia_structured_sources.display());
    println!("cargo:rerun-if-changed={}", out.display());
    println!("cargo:rerun-if-changed={}", candidates_out.display());
    println!("cargo:rerun-if-changed={}", wide_candidates_out.display());
    println!("cargo:rerun-if-changed={}", nvidia_od_out.display());
    println!("cargo:rerun-if-changed={}", nvidia_small_out.display());
    println!("cargo:rerun-if-changed={}", nvidia_structured_out.display());
    println!("cargo:rerun-if-changed={}", rt_counters_out.display());
    println!("cargo:rerun-if-changed={}", local_shadow_avg_out.display());
    println!("cargo:rerun-if-changed={}", road_sample_grad_out.display());
    println!("cargo:rerun-if-changed={}", loop_bounds_out.display());
    println!("cargo:rerun-if-changed={}", wide_loop_bounds_out.display());
    println!("cargo:rerun-if-changed={}", short_wind_out.display());
    println!("cargo:rerun-if-changed={}", wide_short_wind_out.display());
    for (sub, _) in GI_HOLD_DEFINES {
        println!("cargo:rerun-if-changed={}", out.join(sub).display());
        println!("cargo:rerun-if-changed={}", wide_out.join(sub).display());
    }
    for dir in [&out, &wide_out, &intel_out, &wide_intel_out] {
        println!("cargo:rerun-if-changed={}", dir.join("linear-atlas").display());
    }
    println!("cargo:rerun-if-changed={}", short_chain_out.display());
    println!("cargo:rerun-if-changed={}", wide_short_chain_out.display());
    println!("cargo:rerun-if-changed={}", group_vote_out.display());
    println!("cargo:rerun-if-changed={}", wide_group_vote_out.display());
    for dir in [
        &pair_halves_out,
        &short_pair_out,
        &pair_pack_out,
        &wide_pair_halves_out,
        &wide_short_pair_out,
        &wide_pair_pack_out,
    ] {
        println!("cargo:rerun-if-changed={}", dir.display());
    }
    println!("cargo:rerun-if-changed={}", portable_out.display());
    println!("cargo:rerun-if-changed={}", out.join("radeon").display());
    println!("cargo:rerun-if-changed={}", wide_out.join("radeon").display());
    println!("cargo:rerun-if-changed={}", wide_portable_out.display());
    println!("cargo:rerun-if-changed={}", list_words_out.display());
    println!("cargo:rerun-if-changed={}", wide_list_words_out.display());
    println!("cargo:rerun-if-changed={}", intel_out.display());
    println!("cargo:rerun-if-changed={}", wide_intel_out.display());
    println!("cargo:rerun-if-changed={}", wide_out.display());
    println!("cargo:rerun-if-changed={}", wide_nvidia_od_out.display());
    println!("cargo:rerun-if-changed={}", wide_nvidia_small_out.display());
    println!("cargo:rerun-if-changed={}", wide_nvidia_structured_out.display());
    println!("cargo:rerun-if-changed={}", wide_rt_counters_out.display());
    println!("cargo:rerun-if-changed={}", wide_local_shadow_avg_out.display());
    println!("cargo:rerun-if-changed={}", wide_road_sample_grad_out.display());
    println!("cargo:rerun-if-env-changed=DXC");
    println!("cargo:rerun-if-env-changed=XIAOHU_DXC_JOBS");
    println!("cargo:rerun-if-env-changed=VICTORY_DXC_JOBS");
    println!("cargo:rerun-if-env-changed=NUM_JOBS");
    // The compiler is an input too: a newer dxc can emit different DXIL, and
    // an output kept from the old one would never be rebuilt. The compiler's
    // file is watched (`dxc` finds the one a bare name has on the path, and
    // watches `PATH` then); `DXC` itself is watched above. One that is no
    // file cannot be watched: say so, since its outputs are not rebuilt when
    // it is replaced.
    let compiler = dxc();
    if compiler.is_file() {
        println!("cargo:rerun-if-changed={}", compiler.display());
    } else {
        println!(
            "cargo:warning=dxc ({}) is not a file found by DXC, the Windows Kits or PATH: the compiler is not \
             cache-tracked, so replacing it does not rebuild target/shader-replace; name its file in DXC",
            compiler.display()
        );
    }
    let mut files = source_files(&sources).unwrap_or_else(|e| {
        panic!(
            "{e}; include `shaders/replace` (also in sparse checkouts); refusing incomplete build"
        )
    });
    // `source_files` lists one directory: an unexpected subdirectory under it
    // would be skipped without a word, so refuse any other than `nvidia-small`
    // and `nvidia-structured`.
    for path in &files {
        if path.is_dir() && path != &nvidia_small_sources && path != &nvidia_structured_sources {
            panic!(
                "{}: unexpected subdirectories under shaders/replace are not compiled; move its files up",
                path.display()
            );
        }
    }
    files.sort();
    let mut publisher =
        shader_sources::OutputPublisher::open(&repo, &out).unwrap_or_else(|e| panic!("{e}"));
    let mut include = None;
    shader_inputs(&shaders, &mut include);
    // The compiler is an input like an include: an output older than the
    // compiler is rebuilt, so a dxc update does not keep stale DXIL.
    if compiler.is_file() {
        include = include.max(modified(&compiler));
    }
    include = include.max(modified(&Path::new(env!("CARGO_MANIFEST_DIR")).join("build.rs")));
    include = include.max(modified(&Path::new(env!("CARGO_MANIFEST_DIR")).join("build_support/dxil_fused.rs")));
    // (their own programs alone, not the outputs they are made of)
    let mut wide_tools = include;
    for tool in ["wide_loads.rs", "dxc_assembler.rs"] {
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("build_support").join(tool);
        println!("cargo:rerun-if-changed={}", file.display());
        wide_tools = wide_tools.max(modified(&file));
    }
    struct VariantSpec {
        path: PathBuf,
        from: Option<SystemTime>,
        to: PathBuf,
        profile: &'static str,
        opt_flag: &'static str,
        heap_size: Option<u32>,
        rt_counters: bool,
        define: Option<&'static str>,
        words: Vec<String>,
    }

    // The wide builds (`wide_loads`) are made of the outputs of the folders an NVIDIA card's files come
    // from, each in a folder of its own beside them.
    let assembler = compiler.with_file_name("dxcompiler.dll");
    let mut wide_folders: Vec<PathBuf> = Vec::new();
    if cfg!(windows) && assembler.is_file() {
        for dir in [&out, &wide_out] {
            let of = |sub: &str| dir.join(sub);
            wide_folders.extend([dir.clone(), of("list-words"), of("linear-atlas"), of("nvidia-structured"), of("short-wind")]);
            // (the builds for a pair: the ordinary one stands for their root signature, so all or none are wide)
            wide_folders.extend([of("short-chain"), of("pair-halves"), of("short-pair"), of("pair-pack")]);
        }
        for dir in &wide_folders {
            println!("cargo:rerun-if-changed={}", dir.join(WIDE_LOADS_SUBDIR).display());
        }
    } else {
        println!(
            "cargo:warning=no dxcompiler.dll beside dxc ({}): the replacements' wide builds (XIAOHU_WIDE_LOADS) are not made",
            compiler.display()
        );
    }
    let mut failed: Vec<String> = Vec::new();
    let mut expected_rel = std::collections::BTreeSet::new();
    let mut sidecars: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut variant_specs: Vec<VariantSpec> = Vec::new();
    for path in &files {
        let (Some(name), Some(kind)) = (
            path.file_stem().and_then(|s| s.to_str()),
            path.extension().and_then(|e| e.to_str()),
        ) else {
            continue;
        };
        if !matches!(kind, "hlsl" | "views" | "interface" | "words") {
            continue;
        }
        let Some(profile) = profile(name) else {
            failed.push(format!(
                "{}: not named <16 hex digits>.<compute|pixel|vertex|mesh>.{kind}",
                path.display()
            ));
            continue;
        };
        if kind != "hlsl" {
            // A `.views`/`.interface`/`.words` is data for the `.hlsl` of the same
            // name (the stem): one without it would be copied for nothing.
            let source = sources.join(format!("{name}.hlsl"));
            if !source.is_file() {
                failed.push(format!(
                    "{}: no source named {}",
                    path.display(),
                    source.display()
                ));
                continue;
            }
            let file_name = format!("{name}.{kind}");
            expected_rel.insert(PathBuf::from(&file_name));
            sidecars.push((path.clone(), out.join(file_name)));
            continue;
        }
        let from = modified(path);
        let source = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let uses_layout = source.lines().any(|line| {
            line.trim_start().starts_with("#include") && line.contains("view_heap_layout.hlsli")
        });
        let has_rt_counters = source.contains("XIAOHU_RT_COUNTERS");
        let has_local_shadow_avg = source.contains(LOCAL_SHADOW_AVG_DEFINE);
        let has_road_sample_grad = source.contains(ROAD_SAMPLE_GRAD_DEFINE);
        let needs_intel = source.contains(INTEL_DEFINE)
            || source.lines().any(|line| {
                line.trim_start().starts_with("#include") && line.contains("trace_shadow_rays.hlsli")
            });
        let needs_portable = source
            .lines()
            .any(|line| line.trim_start().starts_with("#include") && line.contains(PORTABLE_INCLUDE));
        let needs_short_chain = source.contains(SHORT_CHAIN_DEFINE);
        let needs_pair_halves = source.contains(PAIR_HALVES_DEFINE);
        let needs_short_pair = source.contains(SHORT_PAIR_DEFINE);
        let needs_pair_pack = source.contains(PAIR_PACK_DEFINE);
        let needs_loop_bounds = source
            .lines()
            .any(|line| line.trim_start().starts_with("#include") && line.contains(LOOP_BOUNDS_INCLUDE));
        let needs_short_wind = source
            .lines()
            .any(|line| line.trim_start().starts_with("#include") && line.contains(SHORT_WIND_INCLUDE));
        let needs_gi_hold = source
            .lines()
            .any(|line| line.trim_start().starts_with("#include") && line.contains(GI_HOLD_INCLUDE));
        let needs_group_vote = source
            .lines()
            .any(|line| line.trim_start().starts_with("#include") && line.contains(GROUP_VOTE_INCLUDE));
        let mut variants: Vec<(PathBuf, &'static str, Option<u32>, bool, Option<&'static str>)> =
            vec![(out.clone(), "-O3", uses_layout.then_some(1_000_000), false, None)];
        if name == "191ecaed66eea3b1.compute" {
            variants.push((nvidia_od_out.clone(), "-Od", uses_layout.then_some(1_000_000), false, None));
        }
        if has_rt_counters {
            variants.push((rt_counters_out.clone(), "-O3", uses_layout.then_some(1_000_000), true, None));
        }
        if has_local_shadow_avg {
            variants.push((
                local_shadow_avg_out.clone(),
                "-O3",
                uses_layout.then_some(1_000_000),
                false,
                Some(LOCAL_SHADOW_AVG_DEFINE),
            ));
        }
        if has_road_sample_grad {
            variants.push((
                road_sample_grad_out.clone(),
                "-O3",
                uses_layout.then_some(1_000_000),
                false,
                Some(ROAD_SAMPLE_GRAD_DEFINE),
            ));
        }
        if needs_intel {
            variants.push((intel_out.clone(), "-O3", uses_layout.then_some(1_000_000), false, Some(INTEL_DEFINE)));
        }
        if needs_portable {
            let heap_size = uses_layout.then_some(1_000_000);
            variants.push((portable_out.clone(), "-O3", heap_size, false, Some(PORTABLE_DEFINE)));
        }
        let needs_radeon = source
            .lines()
            .any(|line| line.trim_start().starts_with("#include") && line.contains(RADEON_INCLUDE));
        if needs_radeon {
            variants.push((out.join("radeon"), "-O3", uses_layout.then_some(1_000_000), false, Some(RADEON_DEFINE)));
            if uses_layout {
                variants.push((wide_out.join("radeon"), "-O3", Some(2_097_152), false, Some(RADEON_DEFINE)));
            }
        }
        if needs_loop_bounds {
            let heap_size = uses_layout.then_some(1_000_000);
            variants.push((loop_bounds_out.clone(), "-O3", heap_size, false, Some(LOOP_BOUNDS_DEFINE)));
        }
        if needs_short_wind {
            let heap_size = uses_layout.then_some(1_000_000);
            variants.push((short_wind_out.clone(), "-O3", heap_size, false, Some(SHORT_WIND_DEFINE)));
        }
        let needs_linear_atlas = source
            .lines()
            .any(|line| line.trim_start().starts_with("#include") && line.contains(LINEAR_ATLAS_INCLUDE));
        if needs_linear_atlas {
            for (dir, heap_size) in [(&out, 1_000_000), (&wide_out, 2_097_152)] {
                variants.push((dir.join("linear-atlas"), "-O3", Some(heap_size), false, Some(LINEAR_ATLAS_DEFINE)));
            }
            if needs_intel {
                for (dir, heap_size) in [(&intel_out, 1_000_000), (&wide_intel_out, 2_097_152)] {
                    let to = dir.join("linear-atlas");
                    variants.push((to, "-O3", Some(heap_size), false, Some(LINEAR_ATLAS_GUARDED_DEFINE)));
                }
            }
        }
        if needs_gi_hold {
            for (sub, define) in GI_HOLD_DEFINES {
                variants.push((out.join(sub), "-O3", uses_layout.then_some(1_000_000), false, Some(define)));
                if uses_layout {
                    variants.push((wide_out.join(sub), "-O3", Some(2_097_152), false, Some(define)));
                }
            }
        }
        if needs_short_chain {
            let heap_size = uses_layout.then_some(1_000_000);
            variants.push((short_chain_out.clone(), "-O3", heap_size, false, Some(SHORT_CHAIN_DEFINE)));
        }
        if needs_group_vote {
            let heap_size = uses_layout.then_some(1_000_000);
            variants.push((group_vote_out.clone(), "-O3", heap_size, false, Some(GROUP_VOTE_DEFINE)));
        }
        if needs_pair_halves {
            let heap_size = uses_layout.then_some(1_000_000);
            variants.push((pair_halves_out.clone(), "-O3", heap_size, false, Some(PAIR_HALVES_DEFINE)));
        }
        if needs_short_pair {
            let heap_size = uses_layout.then_some(1_000_000);
            variants.push((short_pair_out.clone(), "-O3", heap_size, false, Some(SHORT_PAIR_DEFINE)));
        }
        if needs_pair_pack {
            let heap_size = uses_layout.then_some(1_000_000);
            variants.push((pair_pack_out.clone(), "-O3", heap_size, false, Some(PAIR_PACK_DEFINE)));
        }
        if uses_layout {
            variants.push((wide_out.clone(), "-O3", Some(2_097_152), false, None));
            if name == "191ecaed66eea3b1.compute" {
                variants.push((wide_nvidia_od_out.clone(), "-Od", Some(2_097_152), false, None));
            }
            if has_rt_counters {
                variants.push((wide_rt_counters_out.clone(), "-O3", Some(2_097_152), true, None));
            }
            if has_local_shadow_avg {
                variants.push((
                    wide_local_shadow_avg_out.clone(),
                    "-O3",
                    Some(2_097_152),
                    false,
                    Some(LOCAL_SHADOW_AVG_DEFINE),
                ));
            }
            if has_road_sample_grad {
                variants.push((
                    wide_road_sample_grad_out.clone(),
                    "-O3",
                    Some(2_097_152),
                    false,
                    Some(ROAD_SAMPLE_GRAD_DEFINE),
                ));
            }
            if needs_intel {
                variants.push((wide_intel_out.clone(), "-O3", Some(2_097_152), false, Some(INTEL_DEFINE)));
            }
            if needs_portable {
                variants.push((wide_portable_out.clone(), "-O3", Some(2_097_152), false, Some(PORTABLE_DEFINE)));
            }
            if needs_loop_bounds {
                variants.push((wide_loop_bounds_out.clone(), "-O3", Some(2_097_152), false, Some(LOOP_BOUNDS_DEFINE)));
            }
            if needs_short_wind {
                variants.push((wide_short_wind_out.clone(), "-O3", Some(2_097_152), false, Some(SHORT_WIND_DEFINE)));
            }
            if needs_short_chain {
                variants.push((wide_short_chain_out.clone(), "-O3", Some(2_097_152), false, Some(SHORT_CHAIN_DEFINE)));
            }
            if needs_group_vote {
                variants.push((wide_group_vote_out.clone(), "-O3", Some(2_097_152), false, Some(GROUP_VOTE_DEFINE)));
            }
            if needs_pair_halves {
                variants.push((wide_pair_halves_out.clone(), "-O3", Some(2_097_152), false, Some(PAIR_HALVES_DEFINE)));
            }
            if needs_short_pair {
                variants.push((wide_short_pair_out.clone(), "-O3", Some(2_097_152), false, Some(SHORT_PAIR_DEFINE)));
            }
            if needs_pair_pack {
                variants.push((wide_pair_pack_out.clone(), "-O3", Some(2_097_152), false, Some(PAIR_PACK_DEFINE)));
            }
        }
        let words_file = sources.join(format!("{name}.words"));
        if words_file.is_file() {
            match word_defines(&words_file) {
                Err(e) => failed.push(e),
                Ok(words) => {
                    let heaps = if uses_layout {
                        vec![(&list_words_out, Some(1_000_000)), (&wide_list_words_out, Some(2_097_152))]
                    } else {
                        vec![(&list_words_out, None)]
                    };
                    for (dir, heap_size) in heaps {
                        let rel_dir = dir.strip_prefix(&out).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
                        let dxil_name = format!("{name}.dxil");
                        expected_rel.insert(rel_dir.join(&dxil_name));
                        variant_specs.push(VariantSpec {
                            path: path.clone(),
                            from: from.max(modified(&words_file)),
                            to: dir.join(dxil_name),
                            profile,
                            opt_flag: "-O3",
                            heap_size,
                            rt_counters: false,
                            define: None,
                            words: words.clone(),
                        });
                    }
                }
            }
        }
        for (dir, opt_flag, heap_size, rt_counters, define) in variants {
            let rel_dir = dir
                .strip_prefix(&out)
                .unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
            let dxil_name = format!("{name}.dxil");
            expected_rel.insert(rel_dir.join(&dxil_name));
            variant_specs.push(VariantSpec {
                path: path.clone(),
                from,
                to: dir.join(dxil_name),
                profile,
                opt_flag,
                heap_size,
                rt_counters,
                define,
                words: Vec::new(),
            });
        }
    }
    // Optional reduced-size `-O3` sidecars in `shaders/replace/nvidia-small/`
    // -> `target/shader-replace/nvidia-small/<name>.dxil` (and wide heap variant),
    // and the structured `-O3` sidecars in `shaders/replace/nvidia-structured/`
    // -> `target/shader-replace/nvidia-structured/<name>.dxil` the same way.
    for (sidecar_sources, sidecar_out, wide_sidecar_out) in [
        (&nvidia_small_sources, &nvidia_small_out, &wide_nvidia_small_out),
        (&nvidia_structured_sources, &nvidia_structured_out, &wide_nvidia_structured_out),
    ] {
        let Ok(entries) = std::fs::read_dir(sidecar_sources) else {
            continue;
        };
        let mut sidecar_files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        sidecar_files.sort();
        for path in sidecar_files {
            let (Some(name), Some(kind)) = (
                path.file_stem().and_then(|s| s.to_str()),
                path.extension().and_then(|e| e.to_str()),
            ) else {
                continue;
            };
            if kind != "hlsl" {
                continue;
            }
            let Some(profile) = profile(name) else {
                failed.push(format!(
                    "{}: not named <16 hex digits>.<compute|pixel|vertex|mesh>.hlsl",
                    path.display()
                ));
                continue;
            };
            let from = modified(&path);
            let source = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let uses_layout = source
                .lines()
                .any(|line| matches!(line.trim(), "#include \"../view_heap_layout.hlsli\"" | "#include \"view_heap_layout.hlsli\""));
            let mut variants: Vec<(PathBuf, &'static str, Option<u32>, bool)> =
                vec![(sidecar_out.clone(), "-O3", uses_layout.then_some(1_000_000), false)];
            if uses_layout {
                variants.push((wide_sidecar_out.clone(), "-O3", Some(2_097_152), false));
            }
            for (dir, opt_flag, heap_size, rt_counters) in variants {
                let rel_dir = dir
                    .strip_prefix(&out)
                    .unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
                let dxil_name = format!("{name}.dxil");
                expected_rel.insert(rel_dir.join(&dxil_name));
                variant_specs.push(VariantSpec {
                    path: path.clone(),
                    from,
                    to: dir.join(dxil_name),
                    profile,
                    opt_flag,
                    heap_size,
                    rt_counters,
                    define: None,
                    words: Vec::new(),
                });
            }
        }
    }
    // Optional opt-in candidate replacements in `shaders/replace-candidates/`
    // -> `target/shader-replace/candidates/<name>.dxil` (and `candidates/heap-2097152/`).
    // Loaded only when `XIAOHU_REPLACE_CANDIDATES=1` (default off).
    if let Ok(entries) = std::fs::read_dir(&candidate_sources) {
        let mut candidate_files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        candidate_files.sort();
        for path in candidate_files {
            if !path.is_file() {
                continue;
            }
            let (Some(name), Some(kind)) = (
                path.file_stem().and_then(|s| s.to_str()),
                path.extension().and_then(|e| e.to_str()),
            ) else {
                continue;
            };
            if !matches!(kind, "hlsl" | "views" | "interface") {
                continue;
            }
            let Some(profile) = profile(name) else {
                failed.push(format!(
                    "{}: not named <16 hex digits>.<compute|pixel|vertex|mesh>.{kind}",
                    path.display()
                ));
                continue;
            };
            if kind != "hlsl" {
                let source = candidate_sources.join(format!("{name}.hlsl"));
                if !source.is_file() {
                    failed.push(format!(
                        "{}: no source named {}",
                        path.display(),
                        source.display()
                    ));
                    continue;
                }
                let rel_dir = candidates_out
                    .strip_prefix(&out)
                    .unwrap_or_else(|e| panic!("{}: {e}", candidates_out.display()));
                let file_name = format!("{name}.{kind}");
                expected_rel.insert(rel_dir.join(&file_name));
                sidecars.push((path.clone(), candidates_out.join(file_name)));
                continue;
            }
            let from = modified(&path);
            let source = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let uses_layout = source.lines().any(|line| {
                line.trim_start().starts_with("#include") && line.contains("view_heap_layout.hlsli")
            });
            let mut variants: Vec<(PathBuf, &'static str, Option<u32>)> =
                vec![(candidates_out.clone(), "-O3", uses_layout.then_some(1_000_000))];
            if uses_layout {
                variants.push((wide_candidates_out.clone(), "-O3", Some(2_097_152)));
            }
            for (dir, opt_flag, heap_size) in variants {
                let rel_dir = dir
                    .strip_prefix(&out)
                    .unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
                let dxil_name = format!("{name}.dxil");
                expected_rel.insert(rel_dir.join(&dxil_name));
                variant_specs.push(VariantSpec {
                    path: path.clone(),
                    from,
                    to: dir.join(dxil_name),
                    profile,
                    opt_flag,
                    heap_size,
                    rt_counters: false,
                    define: None,
                    words: Vec::new(),
                });
            }
        }
    }
    assert!(
        failed.is_empty(),
        "replacement shaders:\n{}",
        failed.join("\n")
    );
    let mut wide_jobs: Vec<(PathBuf, PathBuf)> = Vec::new();
    for spec in &variant_specs {
        let (Some(dir), Some(file)) = (spec.to.parent(), spec.to.file_name()) else { continue };
        if wide_folders.iter().any(|d| d == dir) {
            let to = dir.join(WIDE_LOADS_SUBDIR).join(file);
            expected_rel.insert(to.strip_prefix(&out).unwrap_or_else(|e| panic!("{}: {e}", to.display())).to_path_buf());
            wide_jobs.push((spec.to.clone(), to));
        }
    }
    publisher
        .prepare_targets(&expected_rel)
        .unwrap_or_else(|e| panic!("{e}"));
    for (from, to) in sidecars {
        if let Err(e) = shader_sources::sync_sidecar(&from, &to) {
            failed.push(e);
        }
    }
    let mut jobs: Vec<(
        PathBuf,
        PathBuf,
        &'static str,
        &'static str,
        Option<u32>,
        bool,
        Option<&'static str>,
        Vec<String>,
    )> = Vec::new();
    for spec in variant_specs {
        if modified(&spec.to).is_some_and(|made| Some(made) >= spec.from && Some(made) >= include) {
            continue;
        }
        jobs.push((
            spec.path,
            spec.to,
            spec.profile,
            spec.opt_flag,
            spec.heap_size,
            spec.rt_counters,
            spec.define,
            spec.words,
        ));
    }
    if !jobs.is_empty() {
        // Every job runs in the pool (see `parallel_jobs`), largest first, so
        // the longest compiles never start last and run alone.
        jobs.sort_by_cached_key(|(from, ..)| std::cmp::Reverse(std::fs::metadata(from).map_or(0, |m| m.len())));
        let workers = parallel_jobs().min(jobs.len());
        let next = AtomicUsize::new(0);
        let compile_failed = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some((from, to, profile, opt_flag, heap_size, rt_counters, define, words)) = jobs.get(index)
                        else {
                            break;
                        };
                        if let Err(e) =
                            compile(&compiler, from, to, profile, opt_flag, *heap_size, *rt_counters, *define, words)
                        {
                            compile_failed.lock().unwrap().push((index, e));
                        }
                    }
                });
            }
        });
        let mut compile_failed = compile_failed.into_inner().unwrap();
        compile_failed.sort_by_key(|(index, _)| *index);
        failed.extend(compile_failed.into_iter().map(|(_, e)| e));
    }
    assert!(
        failed.is_empty(),
        "replacement shaders:\n{}",
        failed.join("\n")
    );
    // (an output just made anew is newer than its wide build)
    wide_jobs.retain(|(from, to)| modified(to).is_none_or(|made| Some(made) < modified(from) || Some(made) < wide_tools));
    make_wide_builds(&compiler, &assembler, &wide_jobs);
    let pruned = publisher
        .commit(&expected_rel)
        .unwrap_or_else(|e| panic!("{e}"));
    if !pruned.is_empty() {
        let listed: Vec<String> = pruned.iter().map(|p| p.display().to_string()).collect();
        println!(
            "cargo:warning=pruned stale replacement shader outputs: {}",
            listed.join(", ")
        );
    }
    let untracked = shader_sources::find_untracked_outputs(&out, &expected_rel)
        .unwrap_or_else(|e| panic!("{e}"));
    if !untracked.is_empty() {
        let shown: Vec<String> = untracked
            .iter()
            .take(10)
            .map(|p| p.display().to_string())
            .collect();
        let extra = untracked.len().saturating_sub(shown.len());
        let tail = if extra > 0 {
            format!(" (+{extra} more)")
        } else {
            String::new()
        };
        println!(
            "cargo:warning=target/shader-replace holds {} untracked replacement file(s) not produced by this build: {}{}",
            untracked.len(),
            shown.join(", "),
            tail
        );
    }
    write_replace_manifest(&out, &expected_rel);
}

/// Emits `OUT_DIR/shader_replace_manifest.rs` with the sorted `(relative_path, blake3)` table of
/// every file in `expected_rel`, so the executable can refuse stray or stale replacement files.
fn write_replace_manifest(out: &Path, expected_rel: &std::collections::BTreeSet<PathBuf>) {
    let mut entries: Vec<(String, [u8; 32])> = Vec::with_capacity(expected_rel.len());
    for rel in expected_rel {
        let path = out.join(rel);
        let bytes = std::fs::read(&path)
            .unwrap_or_else(|e| panic!("{}: cannot read compiled replacement output for manifest: {e}", path.display()));
        let norm = rel.to_string_lossy().replace('\\', "/");
        entries.push((norm, *blake3::hash(&bytes).as_bytes()));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let body = shader_sources::format_manifest_rs(&entries);
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR set by cargo"));
    let dst = out_dir.join("shader_replace_manifest.rs");
    shader_sources::write_if_changed(&dst, body.as_bytes())
        .unwrap_or_else(|e| panic!("{}: {e}", dst.display()));
}
