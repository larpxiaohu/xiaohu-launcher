//! Precompiled replacement shaders loaded in place of the translator's output,
//! chosen by the title program's hash (the binding contract: `shaders/replace/README.md`).
//!
//! The folder ([`folder`]) is `XIAOHU_SHADER_REPLACE` (or `VICTORY_SHADER_REPLACE`)
//! when set, else the first holding compiled replacements (`.dxil`) of:
//! - `<exe_dir>\shader-replace` (release distribution layout)
//! - `<exe_dir>\..\shader-replace` (`target\<profile>\victory.exe` -> `target\shader-replace`)
//! - `<exe_dir>\..\..\shader-replace` (`target\<triple>\<profile>\victory.exe` -> `target\shader-replace`)
//! (falling back to the first existing folder only if none holds `.dxil`).
//!
//! The folder taken is logged, with any other set that exists beside it, so a package's older
//! shaders shadowing a local build are visible instead of inferred.
//!
//! If no environment variable was explicitly set and none of those folders exists,
//! [`open`] succeeds with an empty table so generic translation continues seamlessly.
//!
//! The folder holds `<hash>.<stage>.dxil`: the 16 hex digits the layer prints for a
//! program, and `vertex`, `pixel`, `compute` or `mesh`. Only the code is replaced:
//! the translation still runs (or comes from the shader cache, which therefore never
//! holds a replacement) and its [`HostShader`] is kept, its `dxil` swapped for the
//! file's bytes after validating bindings against `PSV0`.
//!
//! Beside a container, `<hash>.<stage>.views` declares the ray-tracing structure views
//! the replacement traces with `RayQuery` ([`View`]). RT replacements (those declaring
//! `.views`, `heap`, or a `RaytracingAccelerationStructure` binding) are applied only
//! when hardware ray tracing is enabled (`xiaohu_shader::emit::hw_rt()`), while non-RT
//! replacements apply unconditionally.
//!
//! A program that does not translate has no interface to take. Its replacement comes
//! with `<hash>.<stage>.interface` ([`Interface`]): the interface is made from the
//! console's layout and that file ([`without_translation`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::{Acquire, Relaxed, Release}};

use xiaohu_shader::emit::sites::{RTAS_VIEWS, SLOT_RT_COUNTS, SLOT_RTAS, USER_RTAS, USER_RTAS_HEAP, is_rtas_slot};
use xiaohu_shader::emit::{
    HostShader, ROOT_CBV_SPACE, SAMPLER_SPACE, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES, StaticSampler, USER_DATA_SPACE,
    USER_GROUP_BASE, USER_TABLE_WORD, USER_ZERO, UserData,
};
use xiaohu_shader::{Container, DxilProgram, FourCC, HwStage, NativeProgram, ResourceType, RootType, ShaderKind};

/// The stages a replacement can be for, as the layer names them.
const STAGES: [(&str, ShaderKind); 4] = [
    ("vertex", ShaderKind::Vertex),
    ("pixel", ShaderKind::Pixel),
    ("compute", ShaderKind::Compute),
    ("mesh", ShaderKind::Mesh),
];

/// The layer's name of a translated program's stage.
pub fn stage_name(stage: HwStage) -> Option<&'static str> {
    match stage {
        HwStage::Vs => Some("vertex"),
        HwStage::Ps => Some("pixel"),
        HwStage::Cs => Some("compute"),
        HwStage::Ms => Some("mesh"),
        _ => None,
    }
}

/// A resource bound by register, as `PSV0` lists it.
#[derive(Debug, Clone, Copy)]
struct Binding {
    /// PSV resource type: 1 sampler, 2 CBV, 3 to 5 SRV (typed, raw,
    /// structured), 6 to 9 UAV (the same, and structured with a counter).
    kind: u32,
    space: u32,
    lower: u32,
    upper: u32,
    /// Whether the resource is a `RaytracingAccelerationStructure` (DXIL
    /// resource kind 16, in the records of `PSV0` version 1 and later; a raw
    /// SRV by its type).
    structure: bool,
}

/// DXIL's resource kind of a `RaytracingAccelerationStructure`.
const KIND_STRUCTURE: u32 = 16;

/// A structure view a replacement declares: the host top level bound at
/// `t<SLOT_RTAS + k> space1` is the one the title's view names that begins
/// at dword `dword` of the descriptor table at root parameter `slot`, as the
/// translation of a substituted walk declares it (`emit::sites`: root SRV
/// `SLOT_RTAS + k` and a user-data dword of kind `USER_RTAS + k` naming the
/// table and dword, which the shader does not read).
///
/// With `positions` (the word after the dword): also the root UAVs
/// `u<SLOT_INSTANCES + k> space1`, the instance array of that top level,
/// `u<SLOT_POOL> space1`, the pool of the bottom levels' copies of their
/// triangles' positions, and `u<SLOT_RT_COUNTS> space1`, the counters the
/// replacement adds to (`crate::rt::POSITION_COUNTS_AT`), all read only but
/// the counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct View {
    k: u8,
    slot: u8,
    dword: u32,
    positions: bool,
}

impl std::fmt::Display for Binding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (class, what) = match self.kind {
            4 if self.structure => ('t', "ray-tracing structure"),
            1 => ('s', "sampler"),
            2 => ('b', "constant buffer"),
            3 => ('t', "typed SRV"),
            4 => ('t', "raw SRV"),
            5 => ('t', "structured SRV"),
            6 => ('u', "typed UAV"),
            7 => ('u', "raw UAV"),
            8 => ('u', "structured UAV"),
            9 => ('u', "structured UAV with a counter"),
            _ => ('?', "resource of unknown type"),
        };
        write!(f, "{what} {class}{}", self.lower)?;
        if self.upper != self.lower {
            write!(f, "..{}", self.upper)?;
        }
        write!(f, " space{}", self.space)
    }
}

/// A compact key for the replacement filename's 16 hexadecimal digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct ReplacementHash(u64);

impl ReplacementHash {
    fn parse(hash: &str) -> Option<Self> {
        if hash.len() != 16 || !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return None;
        }
        u64::from_str_radix(hash, 16).ok().map(Self)
    }
}

/// A usable file of the folder.
struct File {
    path: PathBuf,
    /// The container, its digest set if the file's did not match.
    bytes: Vec<u8>,
    /// Whether the file's digest was wrong (zero: compiled without
    /// validation) and was set.
    digest_set: bool,
    bindings: Vec<Binding>,
    /// The structure views its `.views` file declares (none without one).
    views: Vec<View>,
    /// Its `.views` file has a `heap` line: it picks structures from the view heap.
    heap: bool,
    /// Its `.interface` file, for a program that does not translate.
    interface: Option<Interface>,
    /// Optional unoptimized (`-Od`) sidecar in `nvidia-od/<file>`.
    od: Option<Box<File>>,
    /// Optional reduced-size `-O3` sidecar in `nvidia-small/<file>`.
    small: Option<Box<File>>,
    /// Optional structured `-O3` sidecar in `nvidia-structured/<file>`.
    structured: Option<Box<File>>,
    /// Optional diagnostic sidecar with `rt_count` atomics enabled in `rt-counters/<file>`.
    rt_counters: Option<Box<File>>,
    /// Optional opt-in sidecar compiled with `-DXIAOHU_LOCAL_SHADOW_AVG=1` in
    /// `local-shadow-avg/<file>` (`XIAOHU_LOCAL_SHADOW_AVG=1`, default OFF).
    local_shadow_avg: Option<Box<File>>,
    /// Optional opt-in sidecar compiled with `-DXIAOHU_ROAD_SAMPLE_GRAD=1` in
    /// `road-sample-grad/<file>` ([`road_sample_grad_enabled`], default OFF).
    road_sample_grad: Option<Box<File>>,
    /// Optional opt-in sidecar compiled with `-DXIAOHU_LOOP_BOUNDS=1` in `loop-bounds/<file>`
    /// (`XIAOHU_REPLACE_LOOP_BOUNDS=1`, default OFF): the same program with an end for every
    /// loop whose number of turns it reads from memory.
    loop_bounds: Option<Box<File>>,
    /// Optional opt-in sidecar in `list-words/<file>` that reads the words of its `.words` file
    /// from the root constants ([`list_words_enabled`]).
    list_words: Option<Box<File>>,
    /// What the `.words` file declares: set in a [`File::list_words`] build alone.
    words: Option<Words>,
    /// Optional opt-in sidecar compiled with `-DXIAOHU_SHORT_WIND=1` in `short-wind/<file>`
    /// ([`short_wind_enabled`], default OFF): the foliage without the wind work its result drops.
    short_wind: Option<Box<File>>,
    /// Optional opt-in sidecar compiled with `-DXIAOHU_SHORT_CHAIN` in `short-chain/<file>`
    /// ([`short_chain`], default OFF): a mesh program whose reads go out side by side.
    short_chain: Option<Box<File>>,
    /// Optional opt-in sidecar compiled with `-DXIAOHU_GROUP_VOTE` in `group-vote/<file>`
    /// (`XIAOHU_GROUP_VOTE=1`, default OFF; `crate::group_vote`).
    group_vote: Option<Box<File>>,
    /// True only for a build explicitly loaded from `group-vote/` (`XIAOHU_GROUP_VOTE=1`).
    vote: bool,
    /// Optional opt-in sidecar that sends or takes a colour as halves, in `pair-halves/<file>`
    /// (of a [`File::short_chain`] build: `short-pair/<file>`); used by [`pair_halves`] alone.
    pair_halves: Option<Box<File>>,
    /// Same program and interface compiled for the 2M-slot descriptor heap.
    wide: Option<Box<File>>,
    /// Same program and interface compiled with `XIAOHU_COMMITTED_GUARD` defined (`intel/`),
    /// for an Intel or AMD card under Windows ([`host_build`]); its `wide` is that build for the
    /// 2M-slot heap.
    intel: Option<Box<File>>,
}

impl File {
    /// Whether this replacement executes hardware ray tracing (`RayQuery` / TLAS bindings).
    fn is_rt(&self) -> bool {
        !self.views.is_empty() || self.heap || self.bindings.iter().any(|b| b.structure)
    }
}

/// The usable files of the folder, or why the folder was not read.
static FOLDER: OnceLock<Result<HashMap<(ReplacementHash, &'static str), File>, String>> =
    OnceLock::new();
static EMPTY: OnceLock<HashMap<(ReplacementHash, &'static str), File>> = OnceLock::new();

/// Programs replaced; files refused (when the folder was read, or at a
/// program's first use); files whose program does not translate.
static REPLACED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static UNTRANSLATED: AtomicU64 = AtomicU64::new(0);
/// Programs replaced without a translation (an interface from the layout and the file).
static WITHOUT: AtomicU64 = AtomicU64::new(0);

/// The programs whose replacement in use picks structures from the view heap, by hash.
static HEAP: std::sync::Mutex<Vec<ReplacementHash>> = std::sync::Mutex::new(Vec::new());
/// Lock-free fast-path: false until at least one heap-structure replacement is applied.
static HAS_HEAP: AtomicBool = AtomicBool::new(false);

/// What the folder [`open`] read holds, taken just before [`read`]: its path
/// and every file of it and of its variant folders, by name and bytes
/// ([`folder_identity`]).
static READ_IDENTITY: OnceLock<[u8; 32]> = OnceLock::new();

/// Sorted `(relative_path, blake3)` table of every replacement file produced
/// by this build (`apps/xiaohu/build.rs`), registered before [`open`].
static BUILD_MANIFEST: OnceLock<&'static [(&'static str, [u8; 32])]> = OnceLock::new();

/// Registers the sorted `(relative_path, blake3)` table produced by this build
/// so [`open`] can refuse stray or stale replacement files when
/// `XIAOHU_SHADER_REPLACE_MATCH` is enabled.
pub fn set_build_manifest(manifest: &'static [(&'static str, [u8; 32])]) {
    let _ = BUILD_MANIFEST.set(manifest);
}

/// Whether loaded replacement files must match the build-embedded manifest
/// (`XIAOHU_SHADER_REPLACE_MATCH`, alias `VICTORY_SHADER_REPLACE_MATCH`).
/// Default OFF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MatchMode {
    /// Do not check files against the build manifest (default).
    Off,
    /// Enforce on bundled folders (`bundled == true`); log bypass on explicit custom folders.
    Bundled,
    /// Enforce on both bundled folders and explicit custom `XIAOHU_SHADER_REPLACE` folders.
    Strict,
}

fn parse_match_mode(value: Option<&str>) -> MatchMode {
    match value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        None | Some("0" | "off" | "false" | "no") => MatchMode::Off,
        Some("strict" | "all") => MatchMode::Strict,
        Some("1" | "on" | "true" | "yes" | "bundled") => MatchMode::Bundled,
        Some(other) => {
            tracing::warn!(
                value = other,
                "XIAOHU_SHADER_REPLACE_MATCH: unknown value (expected 0|1|bundled|strict), keeping off"
            );
            MatchMode::Off
        }
    }
}

fn manifest_match_mode() -> MatchMode {
    static MODE: OnceLock<MatchMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let raw = ["XIAOHU_SHADER_REPLACE_MATCH", "VICTORY_SHADER_REPLACE_MATCH"]
            .into_iter()
            .find_map(|k| {
                std::env::var(k)
                    .ok()
                    .map(|v| v.trim().to_owned())
                    .filter(|v| !v.is_empty())
            });
        parse_match_mode(raw.as_deref())
    })
}

#[derive(Clone, Copy)]
struct ExpectedManifest<'a> {
    root: &'a Path,
    entries: &'a [(&'a str, [u8; 32])],
}

impl<'a> ExpectedManifest<'a> {
    fn rel_key(&self, path: &Path) -> Result<String, String> {
        let rel = path.strip_prefix(self.root).map_err(|_| {
            format!(
                "{} lies outside replacement root {}",
                path.display(),
                self.root.display()
            )
        })?;
        let mut parts = Vec::new();
        for comp in rel.components() {
            match comp {
                std::path::Component::Normal(s) => {
                    let s = s
                        .to_str()
                        .ok_or_else(|| format!("{}: non-UTF-8 path", path.display()))?;
                    parts.push(s);
                }
                _ => return Err(format!("{}: invalid relative path", path.display())),
            }
        }
        Ok(parts.join("/"))
    }

    fn verify(&self, path: &Path, bytes: &[u8]) -> Result<(), String> {
        let rel = self.rel_key(path)?;
        verify_manifest_entry(&rel, bytes, self.entries)
    }
}

fn verify_manifest_entry(
    rel: &str,
    bytes: &[u8],
    entries: &[(&str, [u8; 32])],
) -> Result<(), String> {
    let idx = entries.binary_search_by(|(p, _)| p.cmp(&rel)).map_err(|_| {
        format!("{rel} does not belong to this build's replacement manifest (stale or foreign file)")
    })?;
    let expected = &entries[idx].1;
    let actual = blake3::hash(bytes);
    if actual.as_bytes() != expected {
        let exp_hex: String = expected[..8].iter().map(|b| format!("{b:02x}")).collect();
        let got_hex = &actual.to_hex()[..16];
        return Err(format!(
            "{rel} does not match this build's digest (expected {exp_hex}, got {got_hex}); stale file from another build"
        ));
    }
    Ok(())
}

/// What identifies the replacements this run uses, for the pipelines' warm-skip
/// manifest (`pipeline::blobs`): whether they are switched off, whether and why
/// the folder was not read, and what it holds ([`READ_IDENTITY`]).
pub(crate) fn identity() -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(&[u8::from(switched_off()), u8::from(replace_candidates_enabled())]);
    if local_shadow_avg_enabled() {
        hash.update(b"local-shadow-avg=1");
    }
    if road_sample_grad_enabled() {
        hash.update(b"road-sample-grad=1");
    }
    if loop_bounds_enabled() {
        hash.update(b"loop-bounds=1");
    }
    if list_words_enabled() {
        hash.update(b"list-words=1");
    }
    if short_wind_enabled() {
        hash.update(b"short-wind=1");
    }
    if short_chain().any() {
        hash.update(b"short-chain=");
        hash.update(short_chain().asked().as_bytes());
    }
    if crate::group_vote::enabled() {
        hash.update(b"group-vote=1");
    }
    if pair_halves_enabled() {
        hash.update(b"pair-halves=1");
    }
    match manifest_match_mode() {
        MatchMode::Off => {}
        MatchMode::Bundled => {
            hash.update(b"manifest-match=bundled");
        }
        MatchMode::Strict => {
            hash.update(b"manifest-match=strict");
        }
    }
    match FOLDER.get() {
        None => {
            hash.update(b"unopened");
        }
        Some(Err(why)) => {
            hash.update(b"unread");
            hash.update(why.as_bytes());
        }
        Some(Ok(_)) => {
            hash.update(b"read");
            hash.update(READ_IDENTITY.get().map_or(&[0u8; 32][..], |id| &id[..]));
        }
    }
    *hash.finalize().as_bytes()
}

/// The folder's path and its files and those of its variant folders
/// (`heap-2097152`, `nvidia-od`, `candidates` when opt-in candidates are enabled,
/// and `portable` when a switch may ask for it), each by its path in the folder
/// and its bytes, in sorted order; a file that does not read counts by its
/// error's kind.
fn folder_identity(dir: &Path) -> [u8; 32] {
    folder_identity_with(dir, replace_candidates_enabled())
}

/// Reads `paths` on a few threads, the results in the order of `paths`.
/// This is the first time the start opens these hundreds of files. When they
/// are in memory already that is a matter of 40 ms; after a restart of the PC
/// or an update every one waits for the disk and for the virus scanner, and
/// one after the other they held the start for 1 to 5 seconds, once for 16.
/// The later readers ([`read_with_candidates`]) then find them in memory.
fn read_side_by_side(paths: Vec<PathBuf>) -> Vec<std::io::Result<Vec<u8>>> {
    const THREADS: usize = 8;
    if paths.len() < 2 * THREADS {
        return paths.iter().map(std::fs::read).collect();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let done: Vec<OnceLock<std::io::Result<Vec<u8>>>> = paths.iter().map(|_| OnceLock::new()).collect();
    let work = || {
        loop {
            let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let Some(path) = paths.get(i) else { break };
            let _ = done[i].set(std::fs::read(path));
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..THREADS {
            // A thread that cannot be made is not missed: this one reads too.
            let _ = std::thread::Builder::new().name("xiaohu-replace-read".into()).spawn_scoped(scope, work);
        }
        work();
    });
    done.into_iter()
        .zip(&paths)
        .map(|(read, path)| read.into_inner().unwrap_or_else(|| std::fs::read(path)))
        .collect()
}

fn folder_identity_with(dir: &Path, include_candidates: bool) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    let mut part = |bytes: &[u8]| {
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    };
    part(dir.as_os_str().as_encoded_bytes());
    let mut subdirs: Vec<&str> = vec![
        "",
        "heap-2097152",
        "nvidia-od",
        "nvidia-od/heap-2097152",
        "rt-counters",
        "heap-2097152/rt-counters",
        "intel",
        "intel/heap-2097152",
    ];
    if include_candidates {
        subdirs.push("candidates");
        subdirs.push("candidates/heap-2097152");
    }
    if local_shadow_avg_enabled() {
        subdirs.push(LOCAL_SHADOW_AVG_SUBDIR);
        subdirs.push("heap-2097152/local-shadow-avg");
    }
    if road_sample_grad_enabled() {
        subdirs.push(ROAD_SAMPLE_GRAD_SUBDIR);
        subdirs.push("heap-2097152/road-sample-grad");
    }
    if loop_bounds_enabled() {
        subdirs.push(LOOP_BOUNDS_SUBDIR);
        subdirs.push("heap-2097152/loop-bounds");
    }
    if list_words_enabled() {
        subdirs.push(LIST_WORDS_SUBDIR);
        subdirs.push("heap-2097152/list-words");
    }
    if short_wind_enabled() {
        subdirs.push(SHORT_WIND_SUBDIR);
        subdirs.push("heap-2097152/short-wind");
    }
    if short_chain().any() {
        subdirs.push(SHORT_CHAIN_SUBDIR);
        subdirs.push("heap-2097152/short-chain");
    }
    if crate::group_vote::enabled() {
        subdirs.push(GROUP_VOTE_SUBDIR);
        subdirs.push("heap-2097152/group-vote");
    }
    if pair_halves_asked() {
        subdirs.push(PAIR_HALVES_SUBDIR);
        subdirs.push("heap-2097152/pair-halves");
        subdirs.push(SHORT_PAIR_SUBDIR);
        subdirs.push("heap-2097152/short-pair");
    }
    if portable_wanted() {
        subdirs.push(PORTABLE_SUBDIR);
        subdirs.push("heap-2097152/portable");
    }
    for sub in subdirs {
        let at = if sub.is_empty() { dir.to_path_buf() } else { dir.join(sub) };
        let Ok(entries) = std::fs::read_dir(&at) else {
            part(format!("{sub}: none").as_bytes());
            continue;
        };
        let mut names: Vec<_> =
            entries.flatten().filter(|e| e.path().is_file()).map(|e| e.file_name()).collect();
        names.sort();
        part(format!("{sub}: {}", names.len()).as_bytes());
        let read = read_side_by_side(names.iter().map(|name| at.join(name)).collect());
        for (name, bytes) in names.into_iter().zip(read) {
            part(name.as_encoded_bytes());
            match bytes {
                Ok(bytes) => part(&bytes),
                Err(e) => part(format!("unreadable: {:?}", e.kind()).as_bytes()),
            }
        }
    }
    *hash.finalize().as_bytes()
}

/// What `<hash>.<stage>.interface` declares, one per line (`#` begins a comment):
/// - `user <index> group-base`: user-data dword `index` is the number of the first thread
///   group in x (`USER_GROUP_BASE`), which a dispatch in parts sets;
/// - `strides`: the root SRV `t<SLOT_STRIDES> space1`, the stride table of the view heap's
///   buffer views, which also has those views made ready for the dispatch;
/// - `sampler <n> <w0> <w1> <w2> <w3> [compare]`: the immediate sampler `s<n> space0`, the
///   console's four sampler words in hex (a comparison sampler with `compare`), `n` from 0
///   without gaps.
///
/// The rest of the interface is the console layout's (see [`without_translation`]).
#[derive(Debug, Clone, Default)]
struct Interface {
    group_base: Option<u32>,
    strides: bool,
    samplers: Vec<([u32; 4], bool)>,
}

/// What `<hash>.<stage>.words` declares, one per line (`#` begins a comment), all numbers decimal:
/// - `rows <n>`: the rows (four dwords) of root constants the build reads;
/// - `zero <index>`: the user-data dword of the host's zero (`USER_ZERO`), in a graphics program;
/// - `table <index> <root parameter>`: the user-data dword of a view table's offset;
/// - `word <index> <root parameter> <entry>`: user-data dword `index`, one the console layout
///   leaves empty or one after it, is the word of that entry of that view table's list
///   (`USER_TABLE_WORD`).
///
/// The build makes the defines of the program's `list-words/` container from the same file
/// (`apps/xiaohu/build.rs`), so the code and the interface cannot say different things.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Words {
    rows: u32,
    zero: Option<u32>,
    tables: Vec<(u32, u8)>,
    words: Vec<(u32, u8, u32)>,
}

/// The most root constants, in rows, a program with list words takes: what the translator's own
/// cap allows a compute stage (`xiaohu_shader::emit::lower`, `user_words_cap`).
const WORD_ROWS: u32 = 6;

impl Words {
    fn parse(text: &str) -> Result<Words, String> {
        let mut f = Words::default();
        for (n, line) in text.lines().enumerate() {
            let line = line.split('#').next().unwrap_or_default().trim();
            if line.is_empty() {
                continue;
            }
            let bad = |what: &str| format!("line {}: {what}", n + 1);
            let mut parts = line.split_whitespace();
            let name = parts.next().unwrap_or_default();
            let numbers: Vec<u32> =
                parts.map(str::parse).collect::<Result<_, _>>().map_err(|_| bad("not a decimal number"))?;
            let root = |slot: u32| u8::try_from(slot).map_err(|_| bad(&format!("root parameter {slot}")));
            match (name, numbers.as_slice()) {
                ("rows", &[rows]) if f.rows == 0 && (1..=WORD_ROWS).contains(&rows) => f.rows = rows,
                ("zero", &[index]) if f.zero.is_none() => f.zero = Some(index),
                ("table", &[index, slot]) => f.tables.push((index, root(slot)?)),
                ("word", &[index, slot, entry]) => f.words.push((index, root(slot)?, entry)),
                _ => {
                    return Err(bad(
                        "not `rows <n>`, `zero <index>`, `table <index> <root parameter>` or \
                         `word <index> <root parameter> <entry>`, or one said twice",
                    ));
                }
            }
        }
        let mut taken: Vec<u32> = f.zero.into_iter().chain(f.tables.iter().map(|t| t.0)).collect();
        taken.extend(f.words.iter().map(|w| w.0));
        if let Some(index) = taken.iter().find(|&&i| i >= f.rows * 4) {
            return Err(format!("user-data dword {index} lies past its {} rows", f.rows));
        }
        taken.sort_unstable();
        if taken.windows(2).any(|w| w[0] == w[1]) {
            return Err("a user-data dword is named twice".to_owned());
        }
        if f.words.is_empty() {
            return Err("it declares no word".to_owned());
        }
        if let Some(w) = f.words.iter().find(|w| !f.tables.iter().any(|t| t.1 == w.1)) {
            return Err(format!("a word of root parameter {}, whose offset it does not name", w.1));
        }
        Ok(f)
    }

    /// Adds the words to `user_data`, the interface of the program's translation at the console
    /// layout's places, or says why this build does not fit that translation: its tables and its
    /// zero must stand where the build reads them, and its words where nothing else does.
    /// A graphics program without the zero is refused: NVIDIA's driver can give the root
    /// constants of an older draw for a row it knows, and here such a value names a view.
    fn add_to(&self, stage: &str, user_data: &mut Vec<UserData>) -> Result<(), String> {
        let at = |index: u32| user_data.iter().find(|u| u.index == index);
        for &(index, slot) in &self.tables {
            if !at(index).is_some_and(|u| u.root == RootType::Table && u.slot == slot) {
                return Err(format!("the translation's user-data dword {index} is not table {slot}"));
            }
        }
        match self.zero {
            Some(index) if !at(index).is_some_and(|u| u.root == RootType::Other(USER_ZERO)) => {
                return Err(format!("the translation's user-data dword {index} is not the host's zero"));
            }
            None if stage != "compute" => return Err("it names no host's zero".to_owned()),
            _ => {}
        }
        if let Some(w) = self.words.iter().find(|w| at(w.0).is_some()) {
            return Err(format!("the translation uses user-data dword {} itself", w.0));
        }
        if let Some(u) = user_data.iter().find(|u| u.index >= self.rows * 4) {
            return Err(format!("the translation's user-data dword {} lies past its {} rows", u.index, self.rows));
        }
        let root = RootType::Other(USER_TABLE_WORD);
        user_data.extend(self.words.iter().map(|&(index, slot, dword)| UserData { index, slot, root, dword }));
        user_data.sort_by_key(|u| u.index);
        Ok(())
    }
}

/// Selects the descriptor-heap variant matching the active host view heap size.
fn select_heap_variant(file: &File) -> Option<&File> {
    if xiaohu_shader::emit::view_heap_limit() == (1 << 21) - 1 {
        return file.wide.as_deref();
    }
    Some(file)
}

/// Whether program `hash` of `stage` has a replacement file (which [`apply`]
/// may still skip or refuse): its translation then keeps the console
/// layout's user data (`crate::pipeline`), as the replacement's code reads
/// them there. False before [`open`] has read the folder (unit tests that
/// translate without it, for one).
pub(crate) fn has(hash: &str, stage: &str) -> bool {
    let Some(stage) = STAGES.iter().find(|s| s.0 == stage).map(|s| s.0) else {
        return false;
    };
    let Some(hash) = ReplacementHash::parse(hash) else {
        return false;
    };
    FOLDER
        .get()
        .and_then(|f| f.as_ref().ok())
        .is_some_and(|map| map.contains_key(&(hash, stage)))
}

/// Whether the folder has a file for this program, of whichever stage: on some
/// card or with some setting it can be replaced.
pub(crate) fn names_program(hash: u64) -> bool {
    FOLDER
        .get()
        .and_then(|f| f.as_ref().ok())
        .is_some_and(|map| STAGES.iter().any(|s| map.contains_key(&(ReplacementHash(hash), s.0))))
}

/// The usable file for program `hash` of `stage`.
fn file(hash: &str, stage: &str) -> Option<&'static File> {
    let stage = STAGES.iter().find(|s| s.0 == stage)?.0;
    let key = ReplacementHash::parse(hash)?;
    let file = files().get(&(key, stage))?;
    let file = host_build(hash, file, committed_guard())?;
    select_heap_variant(file)
}

/// The replacements whose source reads a ray query's committed hit behind
/// `XIAOHU_COMMITTED_GUARD` (its own, or `trace_shadow_rays.hlsli`'s), the ones
/// `apps/xiaohu/build.rs` also compiles into `intel/`. Kept equal to the sources
/// by `apps/xiaohu/tests/shader_sources.rs`.
const GUARDED: [&str; 60] = [
    "002e93a6cc2aa355",
    "02737aba304c298a",
    "07c93bfb77fecebb",
    "08e50a381bf0a55d",
    "0e64f14fae060d04",
    "0f9382de73901605",
    "0fa0a1fcb90a8d21",
    "1250dc0656b3c091",
    "17829ac71aab4e8d",
    "221925bf9ed4e06e",
    "22f3f0f74693bff9",
    "306e8053bb5c7b83",
    "32ed072b9f845048",
    "3592426e3e9142d8",
    "36f04a4ed0ad1d9b",
    "381ef16494cc782d",
    "3adb6fc86da11a5b",
    "3d121c93c7f9a057",
    "41d9434155880e8a",
    "43ce3255529b200a",
    "47c46db387f30d7e",
    "4e816e1ef600ddcf",
    "534b3645dd344ab2",
    "559d9f0184e15fe3",
    "645f920002a6a43f",
    "693d1d787d4a22eb",
    "6d7fe7745ab9c6d8",
    "7ec122fc9eedf367",
    "813783478ebb80e6",
    "881646f629ed5b13",
    "8e5d070d8d4793ea",
    "96ccb14ef981fd85",
    "9701445db7a7e2f9",
    "9ac4b1d124bf5473",
    "9ad3577822ed8af2",
    "a1b20bc47e3c9597",
    "a41f0b553a07e79d",
    "a74a0746279f960d",
    "a96bb7e19625fc8d",
    "aeb93e0888250bd3",
    "afeea48bbb9913ad",
    "b0f711280e298008",
    "b1e1f8b58b12a8bb",
    "b58eb3ca6ee46427",
    "be1e7049f0bd75d0",
    "be59cd593738e557",
    "c2d3fdeffa839418",
    "c44697c4f620d86e",
    "ca91c1392fd098a4",
    "caf96a3229145fa6",
    "d50c03da6d935d87",
    "d5f6125b52723fc9",
    "dbdbf36298727135",
    "e8c962358d862e3f",
    "e9c39e7efe3c508d",
    "f22a76fcb967ee59",
    "f656e96a62bb116b",
    "f76abe011ea678b3",
    "fb515ca95d694c18",
    "ffd9788ba9fec033",
];

/// Whether replacement `hash` has reads that need the committed guard on a host
/// that takes it ([`GUARDED`]).
pub fn needs_committed_guard(hash: &str) -> bool {
    GUARDED.binary_search(&hash).is_ok()
}

/// Every replacement [`needs_committed_guard`] names, sorted (for the source check in
/// `apps/xiaohu/tests/shader_sources.rs`).
pub fn committed_guard_hashes() -> &'static [&'static str] {
    &GUARDED
}

/// Whether this host takes the replacements' builds with the ray queries' `Committed*`
/// getters behind a `[branch]` guard: where the translator's own ray queries have them so
/// (`xiaohu_shader::emit::intel_forms`: native Windows Intel and AMD hardware cards, or as
/// `XIAOHU_COMMITTED_GUARD` asks). Asked at each call: the host is known once its device is.
fn committed_guard() -> bool {
    xiaohu_shader::emit::intel_forms() & xiaohu_shader::emit::INTEL_COMMITTED_GUARD != 0
}

/// The build of replacement `hash` (`file`) for this host: its `intel/` build where
/// `guard` ([`committed_guard`]) and the folder has one, the file itself on every other
/// host and for every other program. With the guard on, a program that needs it
/// ([`needs_committed_guard`]) and has no `intel/` build in the folder (a partial
/// install) returns `None` so the guarded translation runs instead of unguarded reads.
fn host_build<'a>(hash: &str, file: &'a File, guard: bool) -> Option<&'a File> {
    match file.intel.as_deref() {
        Some(intel) if guard => Some(intel),
        None if guard && needs_committed_guard(hash) => {
            tracing::debug!(hash, "shader replacement: no guarded build, the translation is used");
            None
        }
        _ => Some(file),
    }
}

/// NVIDIA PCI vendor ID (`0x10DE`).
use crate::hwrt_policy::{
    NVIDIA_VENDOR_ID, is_nvidia_blackwell,
};
#[cfg(test)]
use crate::hwrt_policy::{is_nvidia_blackwell_description, is_nvidia_blackwell_device_id};

/// Replacement hash affected by a native Windows NVIDIA RTX 50 (Blackwell)
/// driver DXIL compiler OOM during compute PSO creation, on drivers `616.00`
/// and newer.
const NVIDIA_616_OOM_HASH: &str = "191ecaed66eea3b1";
const NVIDIA_616_OOM_STAGE: &str = "compute";

/// Subfolder under `shader-replace/` holding the `-Od` sidecar DXIL.
const NVIDIA_OD_SUBDIR: &str = "nvidia-od";

/// Subfolder under `shader-replace/` holding the reduced-size `-O3` sidecar DXIL.
const NVIDIA_SMALL_SUBDIR: &str = "nvidia-small";

/// Subfolder under `shader-replace/` holding the structured `-O3` sidecar DXIL.
const NVIDIA_STRUCTURED_SUBDIR: &str = "nvidia-structured";

/// Subfolder under `shader-replace/` holding the diagnostic RT-counters sidecar DXIL.
const RT_COUNTERS_SUBDIR: &str = "rt-counters";

/// Subfolder under `shader-replace/` holding the opt-in local-shadow `/9.0f` average sidecar DXIL.
const LOCAL_SHADOW_AVG_SUBDIR: &str = "local-shadow-avg";

/// Subfolder under `shader-replace/` holding the opt-in road `SampleGrad` sidecar DXIL.
const ROAD_SAMPLE_GRAD_SUBDIR: &str = "road-sample-grad";

/// Subfolder under `shader-replace/` holding the opt-in builds whose loops all have an end.
const LOOP_BOUNDS_SUBDIR: &str = "loop-bounds";

/// Subfolder under `shader-replace/` holding the opt-in foliage builds with less work one behind
/// the other.
const SHORT_WIND_SUBDIR: &str = "short-wind";
/// Subfolder under `shader-replace/` holding the opt-in mesh programs with a shorter chain of reads.
const SHORT_CHAIN_SUBDIR: &str = "short-chain";
/// Subfolder under `shader-replace/` holding the opt-in builds whose mesh groups vote.
const GROUP_VOTE_SUBDIR: &str = "group-vote";

/// Subfolders under `shader-replace/` holding the builds of a mesh and a pixel program that go
/// together ([`pair_halves`]): of the ordinary mesh programs, and of those in `short-chain/`.
const PAIR_HALVES_SUBDIR: &str = "pair-halves";
const SHORT_PAIR_SUBDIR: &str = "short-pair";

/// Subfolder under `shader-replace/` holding opt-in candidate replacements
/// compiled from `shaders/replace-candidates/` (`XIAOHU_REPLACE_CANDIDATES=1`, default off).
const CANDIDATES_SUBDIR: &str = "candidates";

/// The subfolder of the builds that read list words from the root constants ([`Words`]).
const LIST_WORDS_SUBDIR: &str = "list-words";

/// Parses `XIAOHU_REPLACE_CANDIDATES` / `VICTORY_REPLACE_CANDIDATES`.
/// Default OFF (`None`, empty, `0`, `off`, `false`, `no`); `1`/`on`/`true`/`yes` enables.
fn parse_replace_candidates_switch(value: Option<&str>) -> bool {
    match value.map(str::trim).filter(|s| !s.is_empty()) {
        None => false,
        Some(s) => !["0", "off", "false", "no"]
            .iter()
            .any(|off| s.eq_ignore_ascii_case(off)),
    }
}

/// Whether opt-in candidate replacements under `shader-replace/candidates/` are overlaid
/// (`XIAOHU_REPLACE_CANDIDATES`, alias `VICTORY_REPLACE_CANDIDATES`). Default OFF.
pub fn replace_candidates_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let raw = ["XIAOHU_REPLACE_CANDIDATES", "VICTORY_REPLACE_CANDIDATES"]
            .into_iter()
            .find_map(|k| {
                std::env::var(k)
                    .ok()
                    .map(|v| v.trim().to_owned())
                    .filter(|v| !v.is_empty())
            });
        parse_replace_candidates_switch(raw.as_deref())
    })
}

/// Default OFF again since 3.1.7 (owner, 9 Dec 2026): the leaner 3.1.5 variants
/// (about 6 % more frames with ray tracing on) are back; 3.1.6 had the counter
/// variants on after short runs that pointed at stutter, which a later look
/// tied to texture streaming instead (notes rtcount-why.md).
/// `1` / `on` / `true` / `yes` select the counter variants.
fn parse_rt_counters_switch(value: Option<&str>) -> bool {
    match value.map(str::trim).filter(|s| !s.is_empty()) {
        None => false,
        Some(s) => !["0", "off", "false", "no"]
            .iter()
            .any(|off| s.eq_ignore_ascii_case(off)),
    }
}

/// Whether the RT replacement variants with global `rt_count` atomics are used
/// (`XIAOHU_RT_COUNTERS`, alias `VICTORY_RT_COUNTERS`). Read once at startup;
/// default OFF (the 3.1.5 variants); `XIAOHU_RT_COUNTERS=1` selects the counter variants.
pub fn rt_counters_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let raw = ["XIAOHU_RT_COUNTERS", "VICTORY_RT_COUNTERS"]
            .into_iter()
            .find_map(|k| {
                std::env::var(k)
                    .ok()
                    .map(|v| v.trim().to_owned())
                    .filter(|v| !v.is_empty())
            });
        parse_rt_counters_switch(raw.as_deref())
    })
}

/// Whether the opt-in local-shadow 9-sample visibility average replacement
/// sidecars (`b1eb5db361c10621`, `c07823591d4c66c0`) are selected
/// (`XIAOHU_LOCAL_SHADOW_AVG`, alias `VICTORY_LOCAL_SHADOW_AVG`). Default OFF.
pub fn local_shadow_avg_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let raw = ["XIAOHU_LOCAL_SHADOW_AVG", "VICTORY_LOCAL_SHADOW_AVG"]
            .into_iter()
            .find_map(|k| {
                std::env::var(k)
                    .ok()
                    .map(|v| v.trim().to_owned())
                    .filter(|v| !v.is_empty())
            });
        parse_rt_counters_switch(raw.as_deref())
    })
}

/// Whether the road material's replacement is taken as its build with explicit gradients
/// (`road-sample-grad/`): `XIAOHU_REPLACE_ROAD_GRAD` (alias `VICTORY_REPLACE_ROAD_GRAD`), else
/// `XIAOHU_ROAD_SAMPLE_GRAD`. The latter changes the translator too and with it the key of
/// every translated shader; the former only this replacement. Default OFF.
fn road_sample_grad_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        road_sample_grad_of(
            xiaohu_core::switch::asked_either("XIAOHU_REPLACE_ROAD_GRAD", "VICTORY_REPLACE_ROAD_GRAD"),
            xiaohu_shader::emit::road_sample_grad(),
        )
    })
}

fn road_sample_grad_of(replacement: Option<bool>, translator: bool) -> bool {
    replacement.unwrap_or(translator)
}

/// Whether the replacements that read a loop's number of turns from memory are taken as their
/// builds with a cap on it (`XIAOHU_REPLACE_LOOP_BOUNDS`, alias `VICTORY_REPLACE_LOOP_BOUNDS`).
/// On for an Intel card under Windows, else off. A translated loop always has such a cap (the
/// translator's iteration limit); these sources were written without: a count of four billion,
/// read before its bytes arrived, keeps the card until the driver removes it. An Arc B580 stopped
/// seconds into the world with one of them (`2561af9577c47289`) the newest dispatch. Asks the
/// adapter itself, as [`ray_bins_translated`] does, so that the key made before the device is
/// there comes out the same.
pub fn loop_bounds_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let asked =
            xiaohu_core::switch::asked_either("XIAOHU_REPLACE_LOOP_BOUNDS", "VICTORY_REPLACE_LOOP_BOUNDS");
        loop_bounds_for(asked, rules_vendor, crate::host::on_wine)
    })
}

/// [`loop_bounds_enabled`] from what is asked, else from the card's maker.
fn loop_bounds_for(asked: Option<bool>, vendor: impl FnOnce() -> Option<u32>, wine: impl FnOnce() -> bool) -> bool {
    asked.unwrap_or_else(|| vendor() == Some(crate::intelgen::PCI_VENDOR_INTEL) && !wine())
}

/// Whether the foliage of the sun's shadow maps is taken as its builds with less work one behind
/// the other (`short-wind/`, `shaders/replace/short_wind.hlsli`): `XIAOHU_FOLIAGE_SHORT_WIND`
/// (alias `VICTORY_FOLIAGE_SHORT_WIND`), read once. Default OFF.
pub fn short_wind_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_FOLIAGE_SHORT_WIND", "VICTORY_FOLIAGE_SHORT_WIND").unwrap_or(false)
    })
}

/// Which mesh replacements are taken as their builds with a shorter chain of reads
/// (`XIAOHU_REPLACE_SHORT_CHAIN`, alias `VICTORY_REPLACE_SHORT_CHAIN`, default OFF).
#[derive(Debug, Clone, PartialEq, Eq)]
enum ShortChain {
    Off,
    All,
    /// Those whose hash begins with one of these.
    Some(Vec<String>),
}

impl ShortChain {
    /// `0`, `1`, or the beginnings of hashes with commas between.
    fn parse(value: Option<&str>) -> Self {
        let value = value.map(|v| v.trim().to_ascii_lowercase()).unwrap_or_default();
        match value.as_str() {
            "" | "0" | "off" | "false" | "no" => Self::Off,
            "1" | "on" | "true" | "yes" => Self::All,
            list => {
                let parts: Vec<String> =
                    list.split(',').map(|p| p.trim().to_owned()).filter(|p| !p.is_empty()).collect();
                if parts.is_empty() { Self::Off } else { Self::Some(parts) }
            }
        }
    }

    fn any(&self) -> bool {
        *self != Self::Off
    }

    fn takes(&self, hash: &str) -> bool {
        match self {
            Self::Off => false,
            Self::All => true,
            Self::Some(parts) => parts.iter().any(|p| hash.starts_with(p.as_str())),
        }
    }

    /// As it goes into the folder's identity.
    fn asked(&self) -> String {
        match self {
            Self::Off => "0".to_owned(),
            Self::All => "1".to_owned(),
            Self::Some(parts) => parts.join(","),
        }
    }
}

/// [`ShortChain`] as this run asks for it, on an NVIDIA card only: how a group's threads share a
/// wave, and with it what the other order is worth, was measured on one alone.
fn short_chain() -> &'static ShortChain {
    static ASKED: OnceLock<ShortChain> = OnceLock::new();
    ASKED.get_or_init(|| {
        let asked = ["XIAOHU_REPLACE_SHORT_CHAIN", "VICTORY_REPLACE_SHORT_CHAIN"]
            .into_iter()
            .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()));
        let asked = ShortChain::parse(asked.as_deref());
        if asked.any() && rules_vendor() != Some(NVIDIA_VENDOR_ID) {
            return ShortChain::Off;
        }
        asked
    })
}

/// Whether `XIAOHU_REPLACE_PAIR_HALVES` (alias `VICTORY_REPLACE_PAIR_HALVES`, default OFF) is
/// asked on an NVIDIA card: safe to cache at startup before the host device probes barycentrics.
fn pair_halves_asked() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_REPLACE_PAIR_HALVES", "VICTORY_REPLACE_PAIR_HALVES") == Some(true)
            && rules_vendor() == Some(NVIDIA_VENDOR_ID)
    })
}

/// Whether a pipeline of two programs that have such builds takes them ([`pair_halves`];
/// `XIAOHU_REPLACE_PAIR_HALVES`, alias `VICTORY_REPLACE_PAIR_HALVES`, default OFF): on an NVIDIA
/// card alone, whose room for mesh outputs is what they save, and where a pixel program can ask for
/// its barycentrics (`barycentrics_emulated` is checked live because `open` runs before `Host::create`).
fn pair_halves_enabled() -> bool {
    pair_halves_asked() && !xiaohu_shader::emit::barycentrics_emulated()
}

/// The code of the two stages of a mesh pipeline as their builds that go together, if both have one
/// and the pipeline holds the replacements they belong to: `mesh` and `pixel` are each a program's
/// hash and the code the pipeline would take. The mesh program then sends a colour as halves in two
/// numbers and the pixel program mixes it, so one without the other is a wrong picture: a pipeline
/// takes both or neither, and its cached name goes by the codes it takes.
pub(crate) fn pair_halves(
    mesh: (&str, &[u8]),
    pixel: (&str, &[u8]),
) -> Option<[std::sync::Arc<[u8]>; 2]> {
    if !pair_halves_enabled() {
        return None;
    }
    let [ms, ps] = pair_of(
        (active_file(mesh.0, "mesh", false)?, mesh.1),
        (active_file(pixel.0, "pixel", false)?, pixel.1),
    )?;
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if !LOGGED.swap(true, Relaxed) {
        tracing::info!(
            mesh = mesh.0,
            pixel = pixel.0,
            "a mesh and a pixel program send a colour as halves between them (XIAOHU_REPLACE_PAIR_HALVES)"
        );
    }
    Some([std::sync::Arc::from(&ms.bytes[..]), std::sync::Arc::from(&ps.bytes[..])])
}

/// [`pair_halves`] of two files, each with the code the pipeline holds: none if that is not the
/// file's (the translation after a refusal, for one), or a build binds what its file does not.
fn pair_of<'a>(mesh: (&'a File, &[u8]), pixel: (&'a File, &[u8])) -> Option<[&'a File; 2]> {
    let of = |(file, code): (&'a File, &[u8])| {
        let pair = file.pair_halves.as_deref()?;
        let known = |b: &Binding| {
            file.bindings.iter().any(|f| {
                (f.kind, f.space, f.lower, f.upper, f.structure)
                    == (b.kind, b.space, b.lower, b.upper, b.structure)
            })
        };
        (file.bytes == code && pair.bindings.iter().all(known)).then_some(pair)
    };
    Some([of(mesh)?, of(pixel)?])
}

/// The builds of `base` for [`pair_halves`], of its own form and of its [`File::short_chain`].
fn attach_pairs(
    dir: &Path,
    base: &mut File,
    bundled: bool,
    manifest: Option<ExpectedManifest<'_>>,
    refused: &mut u64,
) {
    let pair = sidecar_build(PAIR_HALVES_SUBDIR, dir, base, bundled, manifest, refused);
    base.pair_halves = pair;
    let short = base
        .short_chain
        .is_some()
        .then(|| sidecar_build(SHORT_PAIR_SUBDIR, dir, base, bundled, manifest, refused));
    if let (Some(chain), Some(short)) = (base.short_chain.as_mut(), short) {
        chain.pair_halves = short;
    }
}

/// The build in subfolder `sub` (`loop-bounds/`, `short-wind/`, `short-chain/`) of folder `dir` of the replacement
/// `base`, with `base`'s declarations; `None` where there is none, and with a warning where it
/// does not load.
fn sidecar_build(
    sub: &str,
    dir: &Path,
    base: &File,
    bundled: bool,
    manifest: Option<ExpectedManifest<'_>>,
    refused: &mut u64,
) -> Option<Box<File>> {
    let path = dir.join(sub).join(base.path.file_name()?);
    if !path.is_file() {
        return None;
    }
    match load_checked(&path, bundled, manifest) {
        Ok((_, mut file)) => {
            file.views.clone_from(&base.views);
            file.interface.clone_from(&base.interface);
            file.heap = base.heap;
            Some(Box::new(file))
        }
        Err(why) => {
            *refused += 1;
            tracing::warn!(file = %path.display(), "{sub} shader replacement refused: {why}");
            None
        }
    }
}

/// Which programs read the words of their view tables' lists from the root constants
/// (`XIAOHU_LIST_WORDS`, alias `VICTORY_LIST_WORDS`): `1` both kinds, `replaced` or `translated` one of
/// them, unset or `0` none (the default). The rest of the programs keep their translations, and
/// neither `XIAOHU_USER_DATA_DENSE` nor `XIAOHU_USER_TABLE_WORDS` is needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListWords {
    /// The replacements with a `.words` file ([`list_words_enabled`]).
    pub replaced: bool,
    /// The heavy translated programs (`crate::pipeline`, `HEAVY`).
    pub translated: bool,
}

pub fn list_words_asked() -> ListWords {
    static ASKED: OnceLock<ListWords> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let value = ["XIAOHU_LIST_WORDS", "VICTORY_LIST_WORDS"]
            .into_iter()
            .find_map(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty()));
        list_words_of(value.as_deref())
    })
}

pub fn list_words_of(value: Option<&str>) -> ListWords {
    match value.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("replaced") => ListWords { replaced: true, translated: false },
        Some(v) if v.eq_ignore_ascii_case("translated") => ListWords { replaced: false, translated: true },
        v => {
            let on = xiaohu_core::switch::value_on("XIAOHU_LIST_WORDS", v.map(std::ffi::OsStr::new));
            ListWords { replaced: on, translated: on }
        }
    }
}

/// Whether the replacements with a `.words` file are taken as their builds in `list-words/`: the
/// words of the views they read at fixed places of their tables stand in the root constants, in
/// dwords the console layout leaves empty. NVIDIA cards only (the ordinary builds are the ones made
/// so). Default OFF ([`list_words_asked`]).
pub fn list_words_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let on = list_words_asked().replaced && rules_vendor() == Some(crate::hwrt_policy::NVIDIA_VENDOR_ID);
        if list_words_asked().replaced && !on {
            tracing::warn!("XIAOHU_LIST_WORDS ignored: it is for NVIDIA cards");
        }
        on
    })
}

/// The `list-words/` build in folder `dir` of the replacement `base`, with the words its `.words`
/// file in folder `declared` names; `None` where one of the two is missing, and with a warning
/// where one does not load.
fn list_words_build(
    dir: &Path,
    declared: &Path,
    base: &File,
    bundled: bool,
    manifest: Option<ExpectedManifest<'_>>,
    refused: &mut u64,
) -> Option<Box<File>> {
    let name = base.path.file_name()?;
    let path = dir.join(LIST_WORDS_SUBDIR).join(name);
    let declaration = declared.join(name).with_extension("words");
    if !path.is_file() || !declaration.is_file() {
        return None;
    }
    let made = std::fs::read(&declaration)
        .map_err(|e| format!("its .words file is unreadable: {e}"))
        .and_then(|bytes| {
            if let Some(m) = manifest {
                m.verify(&declaration, &bytes)?;
            }
            String::from_utf8(bytes).map_err(|e| format!("its .words file is not UTF-8: {e}"))
        })
        .and_then(|text| Words::parse(&text))
        .and_then(|words| Ok((words, load_checked(&path, bundled, manifest)?.1)));
    match made {
        Ok((words, mut file)) => {
            file.views.clone_from(&base.views);
            file.interface.clone_from(&base.interface);
            file.heap = base.heap;
            file.words = Some(words);
            Some(Box::new(file))
        }
        Err(why) => {
            *refused += 1;
            tracing::warn!(file = %path.display(), "list-words shader replacement refused: {why}");
            None
        }
    }
}

/// Whether RT replacement diagnostic counters are actively loaded for this run:
/// `XIAOHU_RT_COUNTERS=1`, and a build this card runs has them
/// ([`counts_here`]). Asked by the reports, once the device is there; said
/// once if the switch is on and none has.
pub fn rt_counters_active() -> bool {
    if !rt_counters_enabled() {
        return false;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let (guard, ray_bins) = (committed_guard(), ray_bins_translated());
        let on = files().iter().any(|(&(hash, _), f)| counts_here(&format!("{:016x}", hash.0), f, guard, ray_bins));
        if !on {
            tracing::warn!(
                guarded_builds = guard,
                "XIAOHU_RT_COUNTERS=1, but no replacement this card runs has the counters (the builds for AMD and \
                 Intel cards have none): their numbers stay 0"
            );
        }
        on
    })
}

/// Whether the build of replacement `hash` (`file`) a card runs has the counters
/// of `rt-counters/`, with `guard` as [`committed_guard`] and `ray_bins` as
/// [`ray_bins_translated`] say.
fn counts_here(hash: &str, file: &File, guard: bool, ray_bins: bool) -> bool {
    !left_out_for_ray_bins(hash, ray_bins)
        && host_build(hash, file, guard).and_then(select_heap_variant).is_some_and(|f| f.rt_counters.is_some())
}

/// Selected build for `191ecaed66eea3b1.compute`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShadowReplaceBuild {
    /// Optimized (`-O3`) replacement DXIL.
    O3,
    /// Reduced-size `-O3` sidecar DXIL (`nvidia-small/191ecaed66eea3b1.compute.dxil`).
    Small,
    /// Structured `-O3` sidecar DXIL (`nvidia-structured/191ecaed66eea3b1.compute.dxil`).
    Structured,
    /// Unoptimized (`-Od`) sidecar DXIL (`nvidia-od/191ecaed66eea3b1.compute.dxil`).
    Od,
    /// No replacement: fall back to generic shader translation.
    None,
}

impl ShadowReplaceBuild {
    fn as_str(self) -> &'static str {
        match self {
            Self::O3 => "o3",
            Self::Small => "small",
            Self::Structured => "structured",
            Self::Od => "od",
            Self::None => "none",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ShadowReplaceDecision {
    build: ShadowReplaceBuild,
    reason: &'static str,
    missing_od_sidecar: bool,
    missing_small_sidecar: bool,
}

#[derive(Debug, Clone)]
struct AdapterInfo {
    vendor_id: u32,
    device_id: u32,
    description: String,
    nvidia_driver: Option<u32>,
}

/// Extracts the 5-digit NVIDIA Windows driver version (e.g. `61742` for `617.42`,
/// `56636` for `566.36`) from the 64-bit WDDM UMD version returned by
/// `IDXGIAdapter::CheckInterfaceSupport(&IDXGIDevice::IID)`.
///
/// Windows packs four 16-bit fields `A.B.C.D` into `LARGE_INTEGER`:
/// `A = ver >> 48`, `B = (ver >> 32) & 0xFFFF`, `C = (ver >> 16) & 0xFFFF`,
/// `D = ver & 0xFFFF`. NVIDIA encodes its release branch in `C` (`C >= 10`, e.g.
/// `32.0.16.1742` -> `(16 - 10) * 10000 + 1742 = 61742`).
fn parse_nvidia_umd_version(umd_version: u64) -> Option<u32> {
    let hi_word = ((umd_version >> 16) & 0xFFFF) as u32;
    let lo_word = (umd_version & 0xFFFF) as u32;
    if hi_word < 10 || lo_word >= 10_000 {
        return None;
    }
    Some((hi_word - 10) * 10_000 + lo_word)
}

/// Whether a 5-digit NVIDIA Windows driver version is `616.00` or newer: the
/// drivers whose RTX 50 shader compiler was reported to run out of memory or
/// hang on the `-O3` build of `191ecaed66eea3b1.compute`. The release before
/// stopped at `620.99`; nothing measured said the fault ends there, and
/// testers run newer drivers (621.40), so there is no upper end now: the
/// optimised build is for drivers older than `616.00` on these cards.
/// `XIAOHU_NVIDIA_SHADOW_REPLACE=o3` takes the optimised build regardless.
fn is_nvidia_616_oom_driver(version: u32) -> bool {
    version >= 61_600
}

/// Pure decision function selecting which build of `191ecaed66eea3b1.compute`
/// (`CS_ShadowRenderTiledCascades`) to use.
///
/// Switch values (`XIAOHU_NVIDIA_SHADOW_REPLACE` / `VICTORY_NVIDIA_SHADOW_REPLACE`):
/// - `1` | `o3` | `on` -> optimized `-O3` replacement
/// - `small` -> deduplicated half-size `-O3` sidecar (`nvidia-small/`; falls back to `None` + warning if missing)
/// - `od` -> unoptimized `-Od` sidecar (falls back to `None` + warning if missing)
/// - `0` | `off` | `skip` -> `None` (generic translation)
/// - `auto` / unset -> `force_191ecaed` selects `O3`; otherwise NVIDIA RTX 50
///   (Blackwell) on driver `616.00` or newer uses `None` (generic translation, as
///   the release before did for every NVIDIA card on those drivers), while every
///   other GPU/driver (including RTX 20/30/40 on those drivers) uses `O3`.
///
/// The unoptimised sidecar is never chosen by `auto`: forced on an RTX 4070 /
/// 610.88 it gave the posterised picture in 8 shots of 8 where the optimised
/// build gave none in 9 (6 Dec 2026). It stays reachable with `od` for tests.
#[allow(clippy::too_many_arguments)]
fn decide_nvidia_shadow_replace(
    vendor_id: Option<u32>,
    device_id: Option<u32>,
    adapter_name: Option<&str>,
    driver_version: Option<u32>,
    switch: Option<&str>,
    force_191ecaed: bool,
    has_od_sidecar: bool,
    has_small_sidecar: bool,
) -> ShadowReplaceDecision {
    let normalized = switch
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    match normalized.as_deref() {
        Some("1" | "o3" | "on") => {
            return ShadowReplaceDecision {
                build: ShadowReplaceBuild::O3,
                reason: "switch override (o3)",
                missing_od_sidecar: false,
                missing_small_sidecar: false,
            };
        }
        Some("0" | "off" | "skip") => {
            return ShadowReplaceDecision {
                build: ShadowReplaceBuild::None,
                reason: "switch override (0)",
                missing_od_sidecar: false,
                missing_small_sidecar: false,
            };
        }
        Some("small") => {
            return if has_small_sidecar {
                ShadowReplaceDecision {
                    build: ShadowReplaceBuild::Small,
                    reason: "switch override (small)",
                    missing_od_sidecar: false,
                    missing_small_sidecar: false,
                }
            } else {
                ShadowReplaceDecision {
                    build: ShadowReplaceBuild::None,
                    reason: "switch override (small) requested but nvidia-small sidecar missing; falling back to generic translation",
                    missing_od_sidecar: false,
                    missing_small_sidecar: true,
                }
            };
        }
        Some("od") => {
            return if has_od_sidecar {
                ShadowReplaceDecision {
                    build: ShadowReplaceBuild::Od,
                    reason: "switch override (od)",
                    missing_od_sidecar: false,
                    missing_small_sidecar: false,
                }
            } else {
                ShadowReplaceDecision {
                    build: ShadowReplaceBuild::None,
                    reason: "switch override (od) requested but nvidia-od sidecar missing; falling back to generic translation",
                    missing_od_sidecar: true,
                    missing_small_sidecar: false,
                }
            };
        }
        _ => {}
    }

    if force_191ecaed {
        return ShadowReplaceDecision {
            build: ShadowReplaceBuild::O3,
            reason: "XIAOHU_FORCE_191ECAED=1 override",
            missing_od_sidecar: false,
            missing_small_sidecar: false,
        };
    }

    let blackwell = vendor_id
        .is_some_and(|v| is_nvidia_blackwell(v, device_id.unwrap_or(0), adapter_name));
    if blackwell && driver_version.is_some_and(is_nvidia_616_oom_driver) {
        ShadowReplaceDecision {
            build: ShadowReplaceBuild::None,
            reason: "auto: NVIDIA RTX 50 (Blackwell) on driver 616.00 or newer: the optimised build is left out (driver compiler fault), generic translation; XIAOHU_NVIDIA_SHADOW_REPLACE=small, o3 or od tries a build",
            missing_od_sidecar: false,
            missing_small_sidecar: false,
        }
    } else {
        ShadowReplaceDecision {
            build: ShadowReplaceBuild::O3,
            reason: "auto: optimized build",
            missing_od_sidecar: false,
            missing_small_sidecar: false,
        }
    }
}

/// The reason a `structured` request without its sidecar gives (generic translation).
const STRUCTURED_MISSING: &str =
    "switch override (structured) requested but nvidia-structured sidecar missing; falling back to generic translation";

/// `XIAOHU_NVIDIA_SHADOW_REPLACE=structured`: the structured `-O3` sidecar
/// (`nvidia-structured/`), a rewrite of the main replacement with structured
/// control flow whose `-O3` DXIL is about a quarter of the main build's (for the
/// RTX 50 driver compiler that runs out of memory on the main one). Only this
/// value selects it: every other value, and `auto`, goes to
/// [`decide_nvidia_shadow_replace`] unchanged. Without the sidecar the
/// replacement is left out (generic translation), as `small` and `od` do.
fn structured_shadow_choice(switch: Option<&str>, has_structured_sidecar: bool) -> Option<ShadowReplaceDecision> {
    if !switch.map(str::trim).is_some_and(|s| s.eq_ignore_ascii_case("structured")) {
        return None;
    }
    Some(ShadowReplaceDecision {
        build: if has_structured_sidecar {
            ShadowReplaceBuild::Structured
        } else {
            ShadowReplaceBuild::None
        },
        reason: if has_structured_sidecar {
            "switch override (structured)"
        } else {
            STRUCTURED_MISSING
        },
        missing_od_sidecar: false,
        missing_small_sidecar: false,
    })
}

/// The maker whose rules choose among the replacements: the adapter's
/// ([`native_adapter_info`]), or Intel's in a run that poses as an Arc card.
fn rules_vendor() -> Option<u32> {
    native_adapter_info().map(|a| crate::intelgen::rules_vendor(a.vendor_id))
}

/// Queries the active hardware adapter's PCI IDs, description, and native
/// Windows NVIDIA driver version (5-digit integer, e.g. `61742` for `617.42`;
/// `None` on Wine/Proton or non-NVIDIA GPUs).
fn native_adapter_info() -> Option<&'static AdapterInfo> {
    static INFO: OnceLock<Option<AdapterInfo>> = OnceLock::new();
    INFO.get_or_init(|| {
        use windows::Win32::Graphics::Dxgi::{
            CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1,
        };
        use windows::core::Interface;

        let on_wine = crate::host::on_wine();
        let read_adapter = |adapter: &IDXGIAdapter1| -> Option<AdapterInfo> {
            let desc = crate::adapter_ids::desc(adapter).ok()?;
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                return None;
            }
            let len = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            let description = String::from_utf16_lossy(&desc.Description[..len]);
            let nvidia_driver = if !on_wine && desc.VendorId == NVIDIA_VENDOR_ID {
                // SAFETY: `CheckInterfaceSupport` returns the 64-bit UMD driver version.
                unsafe { adapter.CheckInterfaceSupport(&IDXGIDevice::IID) }
                    .ok()
                    .and_then(|v| parse_nvidia_umd_version(v as u64))
            } else {
                None
            };
            Some(AdapterInfo {
                vendor_id: desc.VendorId,
                device_id: desc.DeviceId,
                description,
                nvidia_driver,
            })
        };

        if let Some((adapter, _, _, _)) = crate::dxgi::hardware_adapter_with_luid() {
            return read_adapter(&adapter);
        }

        // Fallback: enumerate adapters directly via `CreateDXGIFactory1`,
        // preferring an NVIDIA hardware adapter if one is present.
        // SAFETY: plain DXGI factory enumeration.
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.ok()?;
        let mut first_hw: Option<AdapterInfo> = None;
        for i in 0.. {
            // SAFETY: plain DXGI adapter enumeration.
            let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else {
                break;
            };
            let Some(info) = read_adapter(&adapter) else {
                continue;
            };
            if info.vendor_id == NVIDIA_VENDOR_ID {
                return Some(info);
            }
            if first_hw.is_none() {
                first_hw = Some(info);
            }
        }
        first_hw
    })
    .as_ref()
}

/// Reads `XIAOHU_NVIDIA_SHADOW_REPLACE` / `VICTORY_NVIDIA_SHADOW_REPLACE` once.
fn nvidia_shadow_switch() -> Option<&'static str> {
    static SWITCH: OnceLock<Option<String>> = OnceLock::new();
    SWITCH
        .get_or_init(|| {
            ["XIAOHU_NVIDIA_SHADOW_REPLACE", "VICTORY_NVIDIA_SHADOW_REPLACE"]
                .into_iter()
                .find_map(|k| {
                    std::env::var(k)
                        .ok()
                        .map(|v| v.trim().to_owned())
                        .filter(|v| !v.is_empty())
                })
        })
        .as_deref()
}

/// Whether `XIAOHU_FORCE_191ECAED=1` / `VICTORY_FORCE_191ECAED=1` explicitly
/// forces the optimized `-O3` build of `191ecaed66eea3b1.compute`.
fn force_191ecaed() -> bool {
    static FORCE: OnceLock<bool> = OnceLock::new();
    *FORCE.get_or_init(|| {
        ["XIAOHU_FORCE_191ECAED", "VICTORY_FORCE_191ECAED"]
            .into_iter()
            .any(|v| std::env::var_os(v).is_some_and(|val| val == "1"))
    })
}

/// Expected path of the `-Od` sidecar for a loaded replacement file.
fn od_sidecar_path(base_path: &Path) -> PathBuf {
    let dir = base_path.parent().unwrap_or(Path::new("."));
    let fname = base_path.file_name().unwrap_or_default();
    dir.join(NVIDIA_OD_SUBDIR).join(fname)
}

/// Expected path of the reduced-size `-O3` sidecar for a loaded replacement file.
fn small_sidecar_path(base_path: &Path) -> PathBuf {
    let dir = base_path.parent().unwrap_or(Path::new("."));
    let fname = base_path.file_name().unwrap_or_default();
    dir.join(NVIDIA_SMALL_SUBDIR).join(fname)
}

/// Expected path of the structured `-O3` sidecar for a loaded replacement file.
fn structured_sidecar_path(base_path: &Path) -> PathBuf {
    let dir = base_path.parent().unwrap_or(Path::new("."));
    let fname = base_path.file_name().unwrap_or_default();
    dir.join(NVIDIA_STRUCTURED_SUBDIR).join(fname)
}

/// The hand-written replacements added in 3.3.6 and 3.3.10. Each was proven
/// bit-exact against its translation on NVIDIA's 32-lane waves only, and
/// several rely on 32-lane masks and quad reads. On an AMD RX 9060 XT
/// (18 Dec 2026) the G-buffer pixel shader 19acd330 hung the card (device hung
/// at its first ExecuteIndirect): like every pixel and mesh program here
/// it reads the host's zero (`USER_ZERO`), a root constant only
/// NVIDIA's translations declare. Off NVIDIA the translation is used instead,
/// as before 3.3.6. For testing there: `XIAOHU_REPLACE_AMD_SET=safe`
/// ([`AMD_SAFE`]), or `XIAOHU_REPLACE_NVIDIA_ONLY_ANY=1` for all of them.
const NVIDIA_ONLY: [&str; 46] = [
    // (in `shaders/replace-candidates/`)
    "2809db6c31de483d",
    "9d1d228b02e56a96",
    "b1317a69b11072be",
    "915ed81ea580a276",
    "5a51983c7d66607b",
    "8bbcbda6008eaa37",
    "2af15279e972b948",
    "a53a7977fe762268",
    "be6ce5d849d51127",
    "2bf91065944bcff4",
    "2fe078146e7045ff",
    "d4f7cbbbf181e452",
    "19acd330dacc8f32",
    "94d281151ca58b4f",
    "c5d4ff74b695d1f2",
    "1cd9bc634417a981",
    "55679a0547649d0b",
    "3084ebdc38f9b9ec",
    "b0e293b1b8fa5a77",
    "47ec43235084505f",
    "43e24028d4a1faef",
    "6539386abadf88c7",
    "71883e40620a567a",
    "64ea0f3428db6a24",
    "3b8e20bfbc47af72",
    "2dc364df5d3278b8",
    "940c2635dc1312f4",
    "6318f669e4f17d65",
    "f0c91b4d2578f5bf",
    "34fb51b8a0312e82",
    "fd08d25a8c755b78",
    "18bbb989c875c8fb",
    "da22b2adfd4f76d3",
    "adc5c689b0552cc2",
    "89a622617919c92a",
    "903776ba469c8bac",
    "fe660f2d6d57de76",
    "ff2afa5e9a460ff0",
    "9b330a4c15bc3e97",
    "398971d1222d8f95",
    "b3d05023ed08e15e",
    "573d1857e903fab5",
    "a9a0b814cd938ec0",
    "4cde906781d9b043",
    "b37565055f2f7d3b",
    "6695d7f5e3f6d351",
];

/// The replacements of [`NVIDIA_ONLY`] read as sound on a card of another maker, and whether
/// they need their `portable/` build there (the source includes `host_forms.hlsli`): it reads
/// no host zero, which only NVIDIA's translations declare, makes the heap indices of a pixel
/// program scalar and asks a buffer's size through a handle of its own. Compute first, then
/// mesh, then pixel programs: `XIAOHU_REPLACE_AMD_SET=safe,1/2` halves the list in this order.
/// Kept equal to the sources by `apps/xiaohu/tests/shader_sources.rs`.
///
/// Not here, and so never loaded by the set: `a53a7977fe762268`, `be6ce5d849d51127`,
/// `55679a0547649d0b` and `71883e40620a567a`. They run a 64-lane console wave as waves of 32
/// that meet at group barriers, the first and third also in branches; a card with 64 lanes
/// runs their translations without any of it.
const AMD_SAFE: [(&str, bool); 39] = [
    ("915ed81ea580a276", false),
    ("8bbcbda6008eaa37", false),
    ("2bf91065944bcff4", false),
    ("2fe078146e7045ff", false),
    ("2dc364df5d3278b8", false),
    ("940c2635dc1312f4", false),
    ("34fb51b8a0312e82", false),
    ("f0c91b4d2578f5bf", false),
    ("5a51983c7d66607b", true),
    ("fd08d25a8c755b78", true),
    ("18bbb989c875c8fb", true),
    ("da22b2adfd4f76d3", true),
    ("adc5c689b0552cc2", true),
    ("89a622617919c92a", true),
    ("903776ba469c8bac", true),
    ("fe660f2d6d57de76", true),
    ("ff2afa5e9a460ff0", true),
    ("9b330a4c15bc3e97", true),
    ("19acd330dacc8f32", true),
    ("2af15279e972b948", true),
    ("64ea0f3428db6a24", true),
    ("6539386abadf88c7", true),
    ("6318f669e4f17d65", true),
    ("3084ebdc38f9b9ec", true),
    ("b0e293b1b8fa5a77", true),
    ("47ec43235084505f", true),
    ("43e24028d4a1faef", true),
    ("d4f7cbbbf181e452", true),
    ("94d281151ca58b4f", true),
    ("c5d4ff74b695d1f2", true),
    ("1cd9bc634417a981", true),
    ("3b8e20bfbc47af72", true),
    ("398971d1222d8f95", true),
    ("b3d05023ed08e15e", true),
    ("573d1857e903fab5", true),
    ("a9a0b814cd938ec0", true),
    ("4cde906781d9b043", true),
    ("b37565055f2f7d3b", true),
    ("6695d7f5e3f6d351", true),
];

/// The pixel replacements of [`AMD_SAFE`] that sample through a per-lane heap index. Where the
/// translation keeps the console's loop over the lanes instead
/// (`xiaohu_shader::emit::ps_keep_waterfall_enabled`, RDNA 1 under Windows), that sampling
/// hangs the card: they are left out there.
const PER_LANE_HEAP_PIXELS: [&str; 10] = [
    "19acd330dacc8f32",
    "2af15279e972b948",
    "398971d1222d8f95",
    "3b8e20bfbc47af72",
    "4cde906781d9b043",
    "6695d7f5e3f6d351",
    "94d281151ca58b4f",
    "b3d05023ed08e15e",
    "c5d4ff74b695d1f2",
    "d4f7cbbbf181e452",
];

/// The replacement with `SV_Barycentrics` among its inputs. A card without them gets
/// translations with other inputs (`xiaohu_shader::emit::barycentrics_emulated`).
const READS_BARYCENTRICS: &str = "c5d4ff74b695d1f2";

/// Subfolder under `shader-replace/` (and under its `heap-2097152/`) with the builds for a
/// card of another maker.
const PORTABLE_SUBDIR: &str = "portable";

/// Every replacement [`AMD_SAFE`] says needs a `portable/` build, in its order (for the source
/// check in `apps/xiaohu/tests/shader_sources.rs`).
pub fn portable_hashes() -> Vec<&'static str> {
    AMD_SAFE.iter().filter(|s| s.1).map(|s| s.0).collect()
}

/// What `XIAOHU_REPLACE_AMD_SET` chooses.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct MakerSet {
    /// The chosen programs of [`AMD_SAFE`], in its order.
    chosen: Vec<&'static str>,
    /// `here`: on an NVIDIA card too the chosen programs take their `portable/` builds, to look
    /// at the picture they give.
    here: bool,
}

/// Parses `XIAOHU_REPLACE_AMD_SET`: words with commas between them.
/// - `safe` (or `1`, `on`, `true`, `yes`): all of [`AMD_SAFE`]; `0`, `off`, `false`, `no`: none;
/// - `K/N`: only the Kth of N parts of them, so `1/2` and `2/2`, then `1/4` to `4/4` halve the
///   set until one program is left; several of these are taken together;
/// - `<hash>`, 8 to 16 hex digits: this program (without `safe`, only those named);
/// - `-<hash>`: not this program;
/// - `here`: see [`MakerSet::here`].
///
/// A word that is none of these, or names no program of the list, is an error: the caller
/// then loads none, since a tester who mistyped must not believe that a set ran.
fn parse_amd_set(value: Option<&str>) -> Result<MakerSet, String> {
    let find = |digits: &str| -> Result<&'static str, String> {
        let digits = digits.to_ascii_lowercase();
        let hex = (8..=16).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_hexdigit());
        AMD_SAFE
            .iter()
            .map(|s| s.0)
            .find(|hash| hex && hash.starts_with(digits.as_str()))
            .ok_or_else(|| format!("{digits:?} is no word of this switch and no program of the set"))
    };
    let mut set = MakerSet::default();
    let mut all = false;
    let mut off = false;
    let mut parts: Vec<(usize, usize)> = Vec::new();
    let mut with: Vec<&'static str> = Vec::new();
    let mut without: Vec<&'static str> = Vec::new();
    for word in value.unwrap_or_default().split(',').map(str::trim).filter(|w| !w.is_empty()) {
        if ["safe", "1", "on", "true", "yes"].iter().any(|w| word.eq_ignore_ascii_case(w)) {
            all = true;
        } else if ["0", "off", "false", "no"].iter().any(|w| word.eq_ignore_ascii_case(w)) {
            off = true;
        } else if word.eq_ignore_ascii_case("here") {
            set.here = true;
        } else if let Some((k, n)) = word.split_once('/') {
            match (k.trim().parse::<usize>(), n.trim().parse::<usize>()) {
                (Ok(k), Ok(n)) if (1..=n).contains(&k) && n <= AMD_SAFE.len() => parts.push((k, n)),
                _ => return Err(format!("{word:?} is no part K/N of the set")),
            }
        } else if let Some(hash) = word.strip_prefix('-') {
            without.push(find(hash)?);
        } else {
            with.push(find(word)?);
        }
    }
    if off {
        return Ok(MakerSet::default());
    }
    // A part alone, or only programs to leave out, mean the whole set less those.
    let all = all || (with.is_empty() && (!parts.is_empty() || !without.is_empty()));
    let in_parts = |i: usize| {
        let len = AMD_SAFE.len();
        parts.is_empty() || parts.iter().any(|&(k, n)| ((k - 1) * len / n..k * len / n).contains(&i))
    };
    for (i, &(hash, _)) in AMD_SAFE.iter().enumerate() {
        let taken = (all && in_parts(i)) || with.contains(&hash);
        if taken && !without.contains(&hash) {
            set.chosen.push(hash);
        }
    }
    Ok(set)
}

/// `XIAOHU_REPLACE_AMD_SET` (alias `VICTORY_REPLACE_AMD_SET`), read once; off by default.
fn amd_set() -> &'static MakerSet {
    static SET: OnceLock<MakerSet> = OnceLock::new();
    SET.get_or_init(|| {
        let value = std::env::var("XIAOHU_REPLACE_AMD_SET")
            .or_else(|_| std::env::var("VICTORY_REPLACE_AMD_SET"))
            .ok();
        parse_amd_set(value.as_deref()).unwrap_or_else(|why| {
            tracing::warn!("XIAOHU_REPLACE_AMD_SET is not used, none of its replacements load: {why}");
            MakerSet::default()
        })
    })
}

/// `XIAOHU_REPLACE_NVIDIA_ONLY_ANY=1`: all of [`NVIDIA_ONLY`] on any card, the four that
/// [`AMD_SAFE`] leaves out too; those that need a `portable/` build take it.
fn nvidia_only_any() -> bool {
    static ANY: OnceLock<bool> = OnceLock::new();
    *ANY.get_or_init(|| {
        std::env::var("XIAOHU_REPLACE_NVIDIA_ONLY_ANY")
            .or_else(|_| std::env::var("VICTORY_REPLACE_NVIDIA_ONLY_ANY"))
            .is_ok_and(|v| matches!(v.trim(), "1" | "on" | "true" | "yes"))
    })
}

/// Whether a switch may ask for `portable/` builds: they are read only then.
fn portable_wanted() -> bool {
    !amd_set().chosen.is_empty() || nvidia_only_any()
}

/// The build of a replacement a card gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MakerBuild {
    /// The one every card gets, by the rules that follow ([`resolve_file`]).
    Ordinary,
    /// The one in `portable/`.
    Portable,
    /// None: the translation runs.
    LeftOut,
}

/// What of the host decides [`maker_build`].
#[derive(Debug, Clone, Copy, Default)]
struct MakerHost {
    /// `None`: no adapter known, which counts as not NVIDIA.
    vendor_id: Option<u32>,
    any_card: bool,
    /// Pixel translations keep the console's loops over the lanes.
    keeps_waterfall: bool,
    no_barycentrics: bool,
}

/// The build of replacement `hash` for `host` with the programs `set` chooses. Off NVIDIA the
/// programs of [`NVIDIA_ONLY`] load only when they are asked for, and one that needs a
/// `portable/` build never as its ordinary one: that reads a root constant the card's
/// translation does not declare, and takes its tables from what it finds there.
fn maker_build(hash: &str, host: MakerHost, set: &MakerSet) -> MakerBuild {
    let portable = AMD_SAFE.iter().any(|s| s.0 == hash && s.1);
    let chosen = set.chosen.iter().any(|s| *s == hash);
    if host.vendor_id == Some(NVIDIA_VENDOR_ID) {
        return if set.here && portable && chosen {
            MakerBuild::Portable
        } else {
            MakerBuild::Ordinary
        };
    }
    if !NVIDIA_ONLY.contains(&hash) {
        return MakerBuild::Ordinary;
    }
    let refused = (host.keeps_waterfall && PER_LANE_HEAP_PIXELS.contains(&hash))
        || (host.no_barycentrics && hash == READS_BARYCENTRICS);
    if refused || !(host.any_card || chosen) {
        MakerBuild::LeftOut
    } else if portable {
        MakerBuild::Portable
    } else {
        MakerBuild::Ordinary
    }
}

/// [`maker_build`] on this host, saying once what it comes to.
fn maker_choice(hash: &str) -> MakerBuild {
    if !NVIDIA_ONLY.contains(&hash) {
        return MakerBuild::Ordinary;
    }
    let set = amd_set();
    let vendor_id = rules_vendor();
    let host = MakerHost {
        vendor_id,
        any_card: nvidia_only_any(),
        keeps_waterfall: xiaohu_shader::emit::ps_keep_waterfall_enabled(),
        no_barycentrics: xiaohu_shader::emit::barycentrics_emulated(),
    };
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        let vendor = vendor_id.map_or_else(|| "none".to_owned(), |v| format!("0x{v:04x}"));
        let mut loaded: Vec<&str> = Vec::new();
        let (mut portable, mut missing) = (0usize, 0usize);
        for hash in NVIDIA_ONLY {
            match maker_build(hash, host, set) {
                MakerBuild::LeftOut => continue,
                MakerBuild::Ordinary => {}
                MakerBuild::Portable if has_portable(hash) => portable += 1,
                MakerBuild::Portable => {
                    missing += 1;
                    continue;
                }
            }
            loaded.push(&hash[..8]);
        }
        tracing::info!(
            vendor = %vendor,
            count = NVIDIA_ONLY.len(),
            chosen = set.chosen.len(),
            loaded = loaded.len(),
            portable,
            missing,
            "shader replacements proven on NVIDIA only: {} of {} may load on this card, the translations are used for \
             the others (XIAOHU_REPLACE_AMD_SET=safe loads those read as sound on other cards)",
            loaded.len(),
            NVIDIA_ONLY.len()
        );
        if set.here || (vendor_id != Some(NVIDIA_VENDOR_ID) && !loaded.is_empty()) {
            tracing::info!(programs = %loaded.join(","), "XIAOHU_REPLACE_AMD_SET: the replacements that may load");
        }
        if missing > 0 {
            tracing::warn!(
                missing,
                "shader replacements: programs without a usable build in shader-replace\\portable, their translations \
                 are used"
            );
        }
    });
    maker_build(hash, host, set)
}

/// The `portable/` builds by program, each with its build for the 2M-slot heap as `wide`; read
/// by [`open`] only when a switch may ask for them.
static PORTABLE: OnceLock<HashMap<(ReplacementHash, &'static str), File>> = OnceLock::new();

/// Reads the `portable/` builds of the folder `dir`. One that does not load is refused with a
/// warning, and its program's translation runs.
fn read_portable(
    dir: &Path,
    bundled: bool,
    manifest: Option<ExpectedManifest<'_>>,
) -> HashMap<(ReplacementHash, &'static str), File> {
    let read = |path: PathBuf| -> Option<File> {
        if !path.is_file() {
            return None;
        }
        match load_checked(&path, bundled, manifest) {
            Ok((_, file)) => Some(file),
            Err(why) => {
                REFUSED.fetch_add(1, Relaxed);
                tracing::warn!(file = %path.display(), "portable shader replacement refused: {why}");
                None
            }
        }
    };
    let mut out = HashMap::new();
    for hash in portable_hashes() {
        let Some(key) = ReplacementHash::parse(hash) else {
            continue;
        };
        for (stage, _) in STAGES {
            let name = format!("{hash}.{stage}.dxil");
            let Some(mut file) = read(dir.join(PORTABLE_SUBDIR).join(&name)) else {
                continue;
            };
            file.wide = read(dir.join("heap-2097152").join(PORTABLE_SUBDIR).join(&name)).map(Box::new);
            out.insert((key, stage), file);
        }
    }
    out
}

/// The `portable/` build of program `hash` of `stage` for the active heap.
fn portable_file(hash: &str, stage: &str) -> Option<&'static File> {
    let stage = STAGES.iter().find(|s| s.0 == stage)?.0;
    let key = ReplacementHash::parse(hash)?;
    select_heap_variant(PORTABLE.get()?.get(&(key, stage))?)
}

/// Whether the folder has a usable `portable/` build of program `hash`, of whichever stage.
fn has_portable(hash: &str) -> bool {
    STAGES.iter().any(|s| portable_file(hash, s.0).is_some())
}

/// Ray tracing replacements that count rays into bins of a buffer the title views as `R32_UINT`
/// (the ray and shader binning traces, the screen probes' and the V-buffer gathers), and do it
/// with a raw atomic through that typed view. D3D12 does not define this, and Intel's Xe2 driver
/// drops what goes to the elements from 64 on (seen with the exposure histogram
/// `214cae4f6e1ef745`; with one of these shaders an Arc B580 showed water and reflections with
/// blocks missing). The translations take a typed atomic there (`xiaohu_shader::emit::
/// table_atomics`) and trace as many ray queries as the replacements do.
///
/// Not here: the shadow traces' counters (elements 0, 1 and 4) and the water tiles' (0, 8, 16,
/// 24, 32 and 40) lie below 64. Sorted.
const RAY_BIN_COUNTERS: [&str; 20] = [
    "08e50a381bf0a55d",
    "0f9382de73901605",
    "0fa0a1fcb90a8d21",
    "306e8053bb5c7b83",
    "3592426e3e9142d8",
    "36f04a4ed0ad1d9b",
    "381ef16494cc782d",
    "3adb6fc86da11a5b",
    "3d121c93c7f9a057",
    "41d9434155880e8a",
    "6d7fe7745ab9c6d8",
    "8e5d070d8d4793ea",
    "9ac4b1d124bf5473",
    "a74a0746279f960d",
    "aeb93e0888250bd3",
    "b58eb3ca6ee46427",
    "ca91c1392fd098a4",
    "d5f6125b52723fc9",
    "f22a76fcb967ee59",
    "f76abe011ea678b3",
];

/// Whether the replacement `hash` is left out for its counters ([`RAY_BIN_COUNTERS`]), with
/// `on` as [`ray_bins_translated`] says.
fn left_out_for_ray_bins(hash: &str, on: bool) -> bool {
    on && RAY_BIN_COUNTERS.binary_search(&hash).is_ok()
}

/// `XIAOHU_INTEL_RAY_BINS` (alias `VICTORY_INTEL_RAY_BINS`): the programs of
/// [`RAY_BIN_COUNTERS`] run as translated. On for an Intel card under Windows; `0|1` decides on
/// any card. Asks the adapter itself, as [`maker_choice`] does, so that the key made before the
/// device is there comes out the same.
pub(crate) fn ray_bins_translated() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let intel = rules_vendor() == Some(crate::intelgen::PCI_VENDOR_INTEL);
        let on = crate::intelgen::parse_intel_bool(
            "XIAOHU_INTEL_RAY_BINS",
            "VICTORY_INTEL_RAY_BINS",
            intel && !crate::host::on_wine(),
        );
        if on {
            tracing::info!(
                programs = RAY_BIN_COUNTERS.len(),
                "shader replacements: the ray tracing ones that count into bins are left out, their translations run \
                 (XIAOHU_INTEL_RAY_BINS=0 uses them)"
            );
        }
        on
    })
}

/// Replacements that sum up a tile over each half of it. The console's one wave of 64 lanes, a
/// tile of 8 x 8 pixels, runs in them as two waves of 32, and the minimum, sums and tests after
/// the ray are each half's own (`_6215`, `_6306`, `_6329`, `_6334`, `_6384` in the source): the
/// tile's one record is made from its upper four rows, and a shadow's edge in the lower four is
/// left out, which shows as square blocks in the ray traced shadows of lamps. A card with 64
/// lanes runs the translation in one wave, with the same ray query, and gets the whole tile's.
///
/// Not here, though they too run one console wave as two: `0f9382de73901605`,
/// `2561af9577c47289`, `b8f3f7979d6bbc50`, `be1e7049f0bd75d0`, `c44697c4f620d86e`,
/// `ca91c1392fd098a4`, `caf96a3229145fa6`, `d5f6125b52723fc9` and `f76abe011ea678b3`, whose
/// halves meet wherever lanes are read together, or never are. Nor `b0f711280e298008`, a group
/// of one wave of 32: its translation has no ray query, so every ray of it would miss.
const HALF_TILES: [&str; 1] = ["4e816e1ef600ddcf"];

/// Whether the replacement `hash` is left out for its halves ([`HALF_TILES`]), with `on` as
/// [`whole_tiles_translated`] says.
fn left_out_for_half_tiles(hash: &str, on: bool) -> bool {
    on && HALF_TILES.contains(&hash)
}

/// `XIAOHU_AMD_WHOLE_TILES` (alias `VICTORY_AMD_WHOLE_TILES`): the programs of [`HALF_TILES`]
/// run as translated. `auto`: on an AMD card; `0|1` decides on any card. Off where nothing is
/// asked: no such card has run with it yet. Asks the adapter itself, as [`ray_bins_translated`]
/// does.
fn whole_tiles_translated() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let said = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        let asked = said("XIAOHU_AMD_WHOLE_TILES").or_else(|| said("VICTORY_AMD_WHOLE_TILES"));
        let on = whole_tiles_for(asked.as_deref(), rules_vendor);
        if on {
            tracing::info!(
                programs = HALF_TILES.len(),
                "shader replacements: those that sum up half a tile at a time are left out, their translations run \
                 (XIAOHU_AMD_WHOLE_TILES)"
            );
        }
        on
    })
}

/// [`whole_tiles_translated`] from what is asked; with `auto` from the card's maker.
fn whole_tiles_for(asked: Option<&str>, vendor: impl FnOnce() -> Option<u32>) -> bool {
    let Some(asked) = asked else { return false };
    if xiaohu_core::switch::unquoted(asked).eq_ignore_ascii_case("auto") {
        return vendor() == Some(crate::antilag2::PCI_VENDOR_AMD);
    }
    xiaohu_core::switch::asked_in("XIAOHU_AMD_WHOLE_TILES", Some(asked.as_ref())).unwrap_or(false)
}

/// Mesh replacements for rigid plants that are left out on every card. For a draw without a
/// list entry they work out the plant by a division inside a branch; an RTX 4070 gets that
/// wrong for some waves, and pieces of plants come and go from picture to picture. Their
/// translations draw every triangle.
const LOSES_TRIANGLES: [&str; 2] = ["903776ba469c8bac", "adc5c689b0552cc2"];

/// [`resolve_kept_file`], but none for a program whose translation gives the better picture on
/// this card ([`HALF_TILES`]) or on any ([`LOSES_TRIANGLES`]).
fn resolve_file<'a>(hash: &str, stage: &str, base: &'a File, log_decision: bool) -> Option<&'a File> {
    if LOSES_TRIANGLES.contains(&hash) || left_out_for_half_tiles(hash, whole_tiles_translated()) {
        return None;
    }
    let kept = resolve_kept_file(hash, stage, base, log_decision)?;
    // Here and not there: the key that says whether a player's shaders are prepared goes by the
    // files there, and the launcher that asks it need not know this run's switches.
    if let Some(short) = kept.short_chain.as_deref()
        && short_chain().takes(hash)
    {
        if log_decision {
            tracing::info!(hash, stage, "the build with a shorter chain of reads is used (XIAOHU_REPLACE_SHORT_CHAIN)");
        }
        return Some(short);
    }
    if crate::group_vote::enabled()
        && let Some(votes) = kept.group_vote.as_deref()
    {
        return Some(votes);
    }
    if short_wind_enabled()
        && let Some(short) = kept.short_wind.as_deref()
    {
        if log_decision {
            tracing::info!(hash, stage, "XIAOHU_FOLIAGE_SHORT_WIND=1: this foliage program is its short-wind build");
        }
        return Some(short);
    }
    // A build for [`pair_halves`] is of the ordinary build: with list words the pair would never be
    // whole. (Attached only with the switch.)
    if pair_halves_enabled() && kept.pair_halves.is_some() {
        return Some(kept);
    }
    // (attached only with [`list_words_enabled`], and to the ordinary builds)
    Some(kept.list_words.as_deref().unwrap_or(kept))
}

/// Resolves the active `File` variant for `(hash, stage)`, applying the
/// `XIAOHU_RT_COUNTERS` diagnostic variant and the `191ecaed66eea3b1.compute`
/// policy, logging the decision once when `log_decision` is `true`.
fn resolve_kept_file<'a>(hash: &str, stage: &str, base: &'a File, log_decision: bool) -> Option<&'a File> {
    if left_out_for_ray_bins(hash, ray_bins_translated()) {
        return None;
    }
    let base = match maker_choice(hash) {
        MakerBuild::LeftOut => return None,
        MakerBuild::Ordinary => base,
        MakerBuild::Portable => portable_file(hash, stage)?,
    };
    if rt_counters_enabled()
        && let Some(diag) = base.rt_counters.as_deref()
    {
        return Some(diag);
    }
    if local_shadow_avg_enabled()
        && let Some(avg) = base.local_shadow_avg.as_deref()
    {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let n = COUNT.fetch_add(1, Relaxed) + 1;
        if log_decision {
            static LOGGED: AtomicBool = AtomicBool::new(false);
            if !LOGGED.swap(true, Relaxed) {
                tracing::info!(
                    hash,
                    stage,
                    selected = n,
                    "XIAOHU_LOCAL_SHADOW_AVG=1: selected local-shadow /9 average replacement sidecar"
                );
            }
        }
        return Some(avg);
    }
    if road_sample_grad_enabled()
        && let Some(road) = base.road_sample_grad.as_deref()
    {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let n = COUNT.fetch_add(1, Relaxed) + 1;
        if log_decision {
            static LOGGED: AtomicBool = AtomicBool::new(false);
            if !LOGGED.swap(true, Relaxed) {
                tracing::info!(
                    hash,
                    stage,
                    selected = n,
                    "XIAOHU_REPLACE_ROAD_GRAD: selected road SampleGrad replacement sidecar"
                );
            }
        }
        return Some(road);
    }
    if loop_bounds_enabled()
        && let Some(bounded) = base.loop_bounds.as_deref()
    {
        if log_decision {
            static LOGGED: AtomicBool = AtomicBool::new(false);
            if !LOGGED.swap(true, Relaxed) {
                tracing::info!(
                    hash,
                    stage,
                    "replacements with an end for every loop are used (XIAOHU_REPLACE_LOOP_BOUNDS=0 takes the ordinary ones)"
                );
            }
        }
        return Some(bounded);
    }
    if hash != NVIDIA_616_OOM_HASH || stage != NVIDIA_616_OOM_STAGE {
        return Some(base);
    }
    let info = native_adapter_info();
    let vendor_id = info.map(|a| a.vendor_id);
    let device_id = info.map(|a| a.device_id);
    let adapter_name = info.map(|a| a.description.as_str());
    let driver_version = info.and_then(|a| a.nvidia_driver);
    let switch = nvidia_shadow_switch();
    let force = force_191ecaed();
    let decision = structured_shadow_choice(switch, base.structured.is_some()).unwrap_or_else(|| {
        decide_nvidia_shadow_replace(
            vendor_id,
            device_id,
            adapter_name,
            driver_version,
            switch,
            force,
            base.od.is_some(),
            base.small.is_some(),
        )
    });

    if log_decision {
        static LOGGED: AtomicBool = AtomicBool::new(false);
        if !LOGGED.swap(true, Relaxed) {
            let vendor = vendor_id.map_or_else(|| "none".to_owned(), |v| format!("0x{v:04x}"));
            let device = device_id.map_or_else(|| "none".to_owned(), |d| format!("0x{d:04x}"));
            let driver = driver_version
                .map_or_else(|| "none".to_owned(), |v| format!("{}.{:02}", v / 100, v % 100));
            let switch_label = match switch {
                Some(s) => s.to_owned(),
                None if force => "auto (XIAOHU_FORCE_191ECAED=1)".to_owned(),
                None => "auto".to_owned(),
            };
            if decision.missing_od_sidecar {
                let sidecar = od_sidecar_path(&base.path);
                tracing::warn!(
                    hash,
                    stage,
                    file = %sidecar.display(),
                    "nvidia-od sidecar missing or unreadable; falling back to generic translation"
                );
            } else if decision.missing_small_sidecar {
                let sidecar = small_sidecar_path(&base.path);
                tracing::warn!(
                    hash,
                    stage,
                    file = %sidecar.display(),
                    "nvidia-small sidecar missing or unreadable; falling back to generic translation"
                );
            } else if decision.reason == STRUCTURED_MISSING {
                let sidecar = structured_sidecar_path(&base.path);
                tracing::warn!(
                    hash,
                    stage,
                    file = %sidecar.display(),
                    "nvidia-structured sidecar missing or unreadable; falling back to generic translation"
                );
            } else if decision.build == ShadowReplaceBuild::None
                && decision.reason == "switch override (0)"
            {
                tracing::warn!(
                    hash,
                    stage,
                    "shader replacement skipped by XIAOHU_NVIDIA_SHADOW_REPLACE override"
                );
            }
            tracing::info!(
                hash,
                stage,
                build = decision.build.as_str(),
                reason = decision.reason,
                vendor = %vendor,
                device = %device,
                driver = %driver,
                switch = %switch_label,
                "shader replacement build selected for 191ecaed66eea3b1"
            );
        }
    }

    match decision.build {
        ShadowReplaceBuild::O3 => Some(base),
        ShadowReplaceBuild::Small => base.small.as_deref(),
        ShadowReplaceBuild::Structured => base.structured.as_deref(),
        ShadowReplaceBuild::Od => base.od.as_deref(),
        ShadowReplaceBuild::None => None,
    }
}

/// The active replacement file for `(hash, stage)`, after driver/policy selection.
fn active_file(hash: &str, stage: &str, log_decision: bool) -> Option<&'static File> {
    let base = file(hash, stage)?;
    resolve_file(hash, stage, base, log_decision)
}

/// Whether an active replacement shader will be applied for `(hash, stage)`
/// under the current runtime settings (including `hw_rt()` and driver workarounds).
pub fn has_active_replacement(hash: &str, stage: &str) -> bool {
    let Some(f) = active_file(hash, stage, true) else {
        return false;
    };
    !(f.is_rt() && !xiaohu_shader::emit::hw_rt())
}

/// Reads the folder, once. Called at the start of `xiaohu run`, `preload`, and
/// `translate`, before any program is translated.
pub fn open() -> Result<(), String> {
    FOLDER
        .get_or_init(|| {
            if switched_off() {
                tracing::info!(
                    "shader replacements: off (XIAOHU_SHADER_REPLACE=0), every shader is the translation's"
                );
                return Ok(HashMap::new());
            }
            match folder()? {
                Some((dir, bundled)) => {
                    // Before the files load: an edit while reading changes this, so it fails closed.
                    let _ = READ_IDENTITY.set(folder_identity(&dir));
                    let manifest = match (manifest_match_mode(), bundled, BUILD_MANIFEST.get().copied()) {
                        (MatchMode::Off, _, _) => None,
                        (MatchMode::Bundled, false, _) => {
                            tracing::info!(
                                folder = %dir.display(),
                                "XIAOHU_SHADER_REPLACE_MATCH=1: custom XIAOHU_SHADER_REPLACE folder skips build-manifest check (set =strict to enforce)"
                            );
                            None
                        }
                        (_, _, None) => {
                            tracing::warn!(
                                "XIAOHU_SHADER_REPLACE_MATCH is on, but no build manifest was registered for this executable"
                            );
                            None
                        }
                        (_, _, Some(entries)) => Some(ExpectedManifest { root: &dir, entries }),
                    };
                    if portable_wanted() {
                        let _ = PORTABLE.set(read_portable(&dir, bundled, manifest));
                    }
                    read_with_candidates_checked(&dir, replace_candidates_enabled(), bundled, manifest).map(compact)
                }
                None => Ok(HashMap::new()),
            }
        })
        .as_ref()
        .map(|_| ())
        .map_err(Clone::clone)
}

/// `XIAOHU_SHADER_REPLACE=0` (or `off` / `none`; also `VICTORY_SHADER_REPLACE`):
/// no replacement is read and every shader is the translation's, to tell a fault
/// that goes with a replacement from one that does not without moving the folder.
fn switched_off() -> bool {
    for var in ["XIAOHU_SHADER_REPLACE", "VICTORY_SHADER_REPLACE"] {
        if let Ok(v) = std::env::var(var)
            && !v.trim().is_empty()
        {
            return off_value(&v);
        }
    }
    false
}

/// Whether a `XIAOHU_SHADER_REPLACE` value is an off value: `0`, `off` or
/// `none`, in any case, the spaces around it left out. (`OFF` was taken
/// for a folder of that name, and `xiaohu run` stopped at the start.)
fn off_value(value: &str) -> bool {
    let value = value.trim();
    ["0", "off", "none"].iter().any(|off| value.eq_ignore_ascii_case(off))
}

/// The folder a `XIAOHU_SHADER_REPLACE` value names, the spaces around it
/// left out: a cmd line's `set X=<folder> && ...` keeps the one before
/// `&&`, no Windows name ends in a space, and the folder with it could not
/// be read, which stopped `xiaohu run` at the start. Spaces alone name none
/// (the default folders are looked for, as when it is unset).
fn named_folder(value: &std::ffi::OsStr) -> Option<PathBuf> {
    match value.to_str() {
        Some(text) => Some(text.trim()).filter(|t| !t.is_empty()).map(PathBuf::from),
        None => Some(PathBuf::from(value)),
    }
}

/// The usable files, read by [`open`] at the start (empty if [`open`] was not called
/// or no replacement folder was present).
fn files() -> &'static HashMap<(ReplacementHash, &'static str), File> {
    FOLDER
        .get()
        .and_then(|f| f.as_ref().ok())
        .unwrap_or_else(|| EMPTY.get_or_init(HashMap::new))
}

/// Active replacements that cannot be used with the wide descriptor heap.
pub(super) fn missing_wide_variants() -> usize {
    FOLDER
        .get()
        .and_then(|folder| folder.as_ref().ok())
        .map_or(0, |files| files.values().filter(|file| file.wide.is_none()).count())
}

/// Whether a named folder is the package's, including a relative path to it.
fn is_packaged_folder(dir: &Path, exe: &Path) -> bool {
    let Some(parent) = exe.parent() else {
        return false;
    };
    let beside = parent.join("shader-replace");
    dir == beside || matches!((dir.canonicalize(), beside.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// The replacements' folder: `XIAOHU_SHADER_REPLACE` (or `VICTORY_SHADER_REPLACE`)
/// when explicitly set (and not [`switched_off`]), else the first holding compiled
/// replacements (`.dxil`) of:
/// - `<exe_dir>\shader-replace`
/// - `<exe_dir>\..\shader-replace`
/// - `<exe_dir>\..\..\shader-replace`
/// (falling back to the first existing directory only when none holds `.dxil`).
///
/// Also returns whether the folder is a bundled release/build set (`true`) vs
/// an explicit custom folder (`false`).
///
/// Returns `Ok(None)` when no env var is set and none of those folders exists.
fn folder() -> Result<Option<(PathBuf, bool)>, String> {
    for var in ["XIAOHU_SHADER_REPLACE", "VICTORY_SHADER_REPLACE"] {
        if let Some(p) = std::env::var_os(var).as_deref().and_then(named_folder) {
            if p.is_dir() {
                let files = count_dxil(&p);
                let bundled = std::env::current_exe().is_ok_and(|exe| is_packaged_folder(&p, &exe));
                tracing::info!(
                    folder = %p.display(),
                    files,
                    source = var,
                    "shader replacements: the folder taken"
                );
                return Ok(Some((p, bundled)));
            }
            return Err(format!(
                "replacement shaders folder from {var} does not exist: {}",
                p.display()
            ));
        }
    }
    let Ok(exe) = std::env::current_exe() else {
        return Ok(None);
    };
    let at = exe.parent().unwrap_or(Path::new("."));
    let looked = candidates(at);
    let Some(taken) = first_folder(&looked) else {
        tracing::info!(
            looked = %looked.iter().map(|d| d.display().to_string()).collect::<Vec<_>>().join(", "),
            "shader replacements: no shader-replace folder found; using generic translator only"
        );
        return Ok(None);
    };
    let files = count_dxil(&taken);
    tracing::info!(
        folder = %taken.display(),
        files,
        "shader replacements: the folder taken"
    );
    let cwd = std::env::current_dir().ok();
    let others = other_sets(&taken, &looked, cwd.as_deref());
    if !others.is_empty() {
        let others: Vec<String> = others.iter().map(|d| d.display().to_string()).collect();
        tracing::info!(
            folders = %others.join(", "),
            "shader replacements: these other sets exist and are not the one taken"
        );
    }
    Ok(Some((taken, true)))
}

/// Where the replacements' folder is looked for, in order, from the
/// executable's folder `at`: beside the executable (a distribution's
/// layout), then the build tree's `target\shader-replace`, which `build.rs`
/// writes: one level up from `target\<profile>\` (a plain `cargo build`,
/// as the README builds) and two levels up from `target\<target>\<profile>\`
/// (a build with `--target`). `build.rs` writes only `target\shader-replace`,
/// so the folder one level up is tried only when it is `target`: under
/// `--target` it is `target\<target>`, and a stale `shader-replace` left
/// there must not win over the real one.
fn candidates(at: &Path) -> Vec<PathBuf> {
    let up = at.parent().filter(|d| d.file_name().is_some_and(|n| n.eq_ignore_ascii_case("target")));
    [Some(at), up, at.parent().and_then(Path::parent)]
        .into_iter()
        .flatten()
        .map(|d| d.join("shader-replace"))
        .collect()
}

/// Whether `path` is a compiled replacement file (`.dxil`, any case).
fn is_dxil_file(path: &Path) -> bool {
    path.is_file() && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dxil"))
}

/// Whether `dir` is an existing folder holding at least one compiled replacement (`.dxil`).
fn holds_dxil(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|e| is_dxil_file(&e.path()))
}

/// Number of compiled replacement files (`.dxil`) directly inside `dir`.
fn count_dxil(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries.flatten().filter(|e| is_dxil_file(&e.path())).count()
}

/// The first of `looked` that holds at least one compiled replacement (`.dxil`).
/// An empty (or `.dxil`-less) folder earlier in the list never beats a populated
/// set later in the list; falls back to the first existing folder only when none
/// holds a `.dxil` so [`read`] still warns about it.
fn first_folder(looked: &[PathBuf]) -> Option<PathBuf> {
    looked
        .iter()
        .find(|d| holds_dxil(d))
        .or_else(|| looked.iter().find(|d| d.is_dir()))
        .cloned()
}

/// The sets that exist and are not `taken`: the candidates after it, and the
/// checkout's own build output when the working directory `cwd` is a
/// repository root -- a set a package's layout never searches. Named in the
/// log only: the folder taken stays [`first_folder`]'s, so a distribution's
/// install is never overridden by whichever checkout the shell happens to be in.
fn other_sets(taken: &Path, looked: &[PathBuf], cwd: Option<&Path>) -> Vec<PathBuf> {
    let mut others: Vec<PathBuf> =
        looked.iter().filter(|dir| dir.as_path() != taken && dir.is_dir()).cloned().collect();
    let built = cwd
        .and_then(checkout_build_output)
        .filter(|built| built != taken && !others.contains(built));
    if let Some(built) = built {
        others.push(built);
    }
    others
}

/// A checkout's own `target\shader-replace`, when `cwd` is the repository root
/// (`Cargo.toml` beside it). `build.rs` writes that folder.
fn checkout_build_output(cwd: &Path) -> Option<PathBuf> {
    let built = cwd.join("target").join("shader-replace");
    (cwd.join("Cargo.toml").is_file() && built.is_dir()).then_some(built)
}

#[cfg(test)]
fn read(dir: &Path) -> Result<HashMap<(String, &'static str), File>, String> {
    read_with_candidates(dir, replace_candidates_enabled(), false)
}

#[cfg(test)]
fn read_with_candidates(
    dir: &Path,
    include_candidates: bool,
    bundled: bool,
) -> Result<HashMap<(String, &'static str), File>, String> {
    read_with_candidates_checked(dir, include_candidates, bundled, None)
}

fn read_with_candidates_checked(
    dir: &Path,
    include_candidates: bool,
    bundled: bool,
    manifest: Option<ExpectedManifest<'_>>,
) -> Result<HashMap<(String, &'static str), File>, String> {
    let mut files = HashMap::new();
    let mut refused = 0u64;
    let entries = std::fs::read_dir(dir)
        .map_err(|e| format!("the replacement shaders' folder {} cannot be read: {e}", dir.display()))?;
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
    paths.sort();
    // The names as this pass saw them, for the warning below (no second listing).
    let names = file_names(&paths);
    let (declarations, paths): (Vec<PathBuf>, Vec<PathBuf>) =
        paths.into_iter().partition(|p| p.extension().is_some_and(|e| e == "views"));
    let (interfaces, paths): (Vec<PathBuf>, Vec<PathBuf>) =
        paths.into_iter().partition(|p| p.extension().is_some_and(|e| e == "interface"));
    // (a `.words` file is read with the build it is for, `list_words_build`)
    let paths: Vec<PathBuf> =
        paths.into_iter().filter(|p| p.extension().is_none_or(|e| e != "words")).collect();
    for path in paths {
        if path.extension().is_some_and(|e| e == "part") {
            continue;
        }
        match load_checked(&path, bundled, manifest) {
            Ok((key, file)) => {
                files.insert(key, file);
            }
            Err(why) => {
                refused += 1;
                tracing::warn!(file = %path.display(), "shader replacement refused: {why}; the translation is used");
            }
        }
    }
    for path in declarations {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let declared = key(name, ".views").ok_or_else(|| {
            "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.views".to_owned()
        });
        let declared = declared.and_then(|(hash, stage, _)| {
            let key = (hash, stage);
            if !files.contains_key(&key) {
                return Err(format!(
                    "a declaration of structure views with no usable {}.{}.dxil beside it",
                    key.0, key.1
                ));
            }
            let views = views_checked(&path, manifest);
            match views {
                Ok((views, heap)) => {
                    let file = files.get_mut(&key).expect("checked above");
                    file.views = views;
                    file.heap = heap;
                    Ok(())
                }
                Err(why) => {
                    // The container was written to trace these views: without them it is not used.
                    let name = files.remove(&key).map(|f| f.path.display().to_string()).unwrap_or_default();
                    Err(format!("{why}; the replacement {name} beside it is not used"))
                }
            }
        });
        if let Err(why) = declared {
            refused += 1;
            tracing::warn!(file = %path.display(), "shader replacement refused: {why}; the translation is used");
        }
    }
    for path in interfaces {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let declared = key(name, ".interface")
            .ok_or_else(|| "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.interface".to_owned())
            .and_then(|(hash, stage, _)| {
                let key = (hash, stage);
                if !files.contains_key(&key) {
                    return Err(format!("an interface with no usable {}.{}.dxil beside it", key.0, key.1));
                }
                let interface = read_interface_checked(&path, manifest)?;
                files.get_mut(&key).expect("checked above").interface = Some(interface);
                Ok(())
            });
        if let Err(why) = declared {
            refused += 1;
            tracing::warn!(file = %path.display(), "shader replacement interface refused: {why}");
        }
    }
    // Attach optional `-Od` sidecars from `nvidia-od/<file>` (inheriting the base
    // file's views and interface). A corrupt sidecar warns and is ignored without
    // refusing the base `-O3` replacement.
    let od_dir = dir.join(NVIDIA_OD_SUBDIR);
    if od_dir.is_dir() {
        for base in files.values_mut() {
            let Some(fname) = base.path.file_name() else {
                continue;
            };
            let od_path = od_dir.join(fname);
            if !od_path.is_file() {
                continue;
            }
            match load_checked(&od_path, bundled, manifest) {
                Ok((_, mut od_file)) => {
                    od_file.views.clone_from(&base.views);
                    od_file.interface.clone_from(&base.interface);
                    od_file.heap = base.heap;
                    base.od = Some(Box::new(od_file));
                }
                Err(why) => {
                    refused += 1;
                    tracing::warn!(
                        file = %od_path.display(),
                        "nvidia-od shader replacement refused: {why}"
                    );
                }
            }
        }
    }
    // Attach optional reduced-size `-O3` sidecars from `nvidia-small/<file>`.
    let small_dir = dir.join(NVIDIA_SMALL_SUBDIR);
    if small_dir.is_dir() {
        for base in files.values_mut() {
            let Some(fname) = base.path.file_name() else {
                continue;
            };
            let small_path = small_dir.join(fname);
            if !small_path.is_file() {
                continue;
            }
            match load_checked(&small_path, bundled, manifest) {
                Ok((_, mut small_file)) => {
                    small_file.views.clone_from(&base.views);
                    small_file.interface.clone_from(&base.interface);
                    small_file.heap = base.heap;
                    base.small = Some(Box::new(small_file));
                }
                Err(why) => {
                    refused += 1;
                    tracing::warn!(
                        file = %small_path.display(),
                        "nvidia-small shader replacement refused: {why}"
                    );
                }
            }
        }
    }
    // Attach optional structured `-O3` sidecars from `nvidia-structured/<file>`.
    let structured_dir = dir.join(NVIDIA_STRUCTURED_SUBDIR);
    if structured_dir.is_dir() {
        for base in files.values_mut() {
            let Some(fname) = base.path.file_name() else {
                continue;
            };
            let structured_path = structured_dir.join(fname);
            if !structured_path.is_file() {
                continue;
            }
            match load_checked(&structured_path, bundled, manifest) {
                Ok((_, mut structured_file)) => {
                    structured_file.views.clone_from(&base.views);
                    structured_file.interface.clone_from(&base.interface);
                    structured_file.heap = base.heap;
                    base.structured = Some(Box::new(structured_file));
                }
                Err(why) => {
                    refused += 1;
                    tracing::warn!(
                        file = %structured_path.display(),
                        "nvidia-structured shader replacement refused: {why}"
                    );
                }
            }
        }
    }
    // Attach optional diagnostic RT-counters sidecars from `rt-counters/<file>`.
    let rt_counters_dir = dir.join(RT_COUNTERS_SUBDIR);
    if rt_counters_dir.is_dir() {
        for base in files.values_mut() {
            let Some(fname) = base.path.file_name() else {
                continue;
            };
            let counters_path = rt_counters_dir.join(fname);
            if !counters_path.is_file() {
                continue;
            }
            match load_checked(&counters_path, bundled, manifest) {
                Ok((_, mut counters_file)) => {
                    counters_file.views.clone_from(&base.views);
                    counters_file.interface.clone_from(&base.interface);
                    counters_file.heap = base.heap;
                    base.rt_counters = Some(Box::new(counters_file));
                }
                Err(why) => {
                    refused += 1;
                    tracing::warn!(
                        file = %counters_path.display(),
                        "rt-counters shader replacement refused: {why}"
                    );
                }
            }
        }
    }
    // Attach optional opt-in local-shadow `/9.0f` average sidecars from `local-shadow-avg/<file>`.
    let local_shadow_avg_dir = dir.join(LOCAL_SHADOW_AVG_SUBDIR);
    if local_shadow_avg_dir.is_dir() {
        for base in files.values_mut() {
            let Some(fname) = base.path.file_name() else {
                continue;
            };
            let avg_path = local_shadow_avg_dir.join(fname);
            if !avg_path.is_file() {
                continue;
            }
            match load_checked(&avg_path, bundled, manifest) {
                Ok((_, mut avg_file)) => {
                    avg_file.views.clone_from(&base.views);
                    avg_file.interface.clone_from(&base.interface);
                    avg_file.heap = base.heap;
                    base.local_shadow_avg = Some(Box::new(avg_file));
                }
                Err(why) => {
                    refused += 1;
                    tracing::warn!(
                        file = %avg_path.display(),
                        "local-shadow-avg shader replacement refused: {why}"
                    );
                }
            }
        }
    }
    // Attach optional opt-in road `SampleGrad` sidecars from `road-sample-grad/<file>`.
    let road_sample_grad_dir = dir.join(ROAD_SAMPLE_GRAD_SUBDIR);
    if road_sample_grad_dir.is_dir() {
        for base in files.values_mut() {
            let Some(fname) = base.path.file_name() else {
                continue;
            };
            let road_path = road_sample_grad_dir.join(fname);
            if !road_path.is_file() {
                continue;
            }
            match load_checked(&road_path, bundled, manifest) {
                Ok((_, mut road_file)) => {
                    road_file.views.clone_from(&base.views);
                    road_file.interface.clone_from(&base.interface);
                    road_file.heap = base.heap;
                    base.road_sample_grad = Some(Box::new(road_file));
                }
                Err(why) => {
                    refused += 1;
                    tracing::warn!(
                        file = %road_path.display(),
                        "road-sample-grad shader replacement refused: {why}"
                    );
                }
            }
        }
    }
    // Attach the opt-in builds with an end for every loop from `loop-bounds/<file>`.
    if loop_bounds_enabled() {
        for base in files.values_mut() {
            let bounded = sidecar_build(LOOP_BOUNDS_SUBDIR, dir, base, bundled, manifest, &mut refused);
            base.loop_bounds = bounded;
        }
    }
    // Attach the opt-in builds with list words from `list-words/<file>`.
    if list_words_enabled() {
        for base in files.values_mut() {
            let listed = list_words_build(dir, dir, base, bundled, manifest, &mut refused);
            base.list_words = listed;
        }
    }
    // Attach the opt-in foliage builds from `short-wind/<file>`.
    if short_wind_enabled() {
        for base in files.values_mut() {
            let short = sidecar_build(SHORT_WIND_SUBDIR, dir, base, bundled, manifest, &mut refused);
            base.short_wind = short;
        }
    }
    // And the opt-in mesh programs with a shorter chain of reads from `short-chain/<file>`.
    if short_chain().any() {
        for base in files.values_mut() {
            let short = sidecar_build(SHORT_CHAIN_SUBDIR, dir, base, bundled, manifest, &mut refused);
            base.short_chain = short;
        }
    }
    // And those whose mesh groups vote, from `group-vote/<file>`.
    if crate::group_vote::enabled() {
        for base in files.values_mut() {
            let mut votes = sidecar_build(GROUP_VOTE_SUBDIR, dir, base, bundled, manifest, &mut refused);
            if let Some(v) = votes.as_mut() {
                v.vote = true;
            }
            base.group_vote = votes;
        }
    }
    if pair_halves_asked() {
        for base in files.values_mut() {
            attach_pairs(dir, base, bundled, manifest, &mut refused);
        }
    }
    // A wide variant inherits the portable file's interface and structure views.
    // Only installed replacements qualify, so removing one also removes its variant.
    // If matching wide `-Od`, `-O3` small, structured `-O3`, or `rt-counters` sidecars exist under
    // `heap-2097152/`, attach them to `wide.od` / `wide.small` / `wide.structured` /
    // `wide.rt_counters`.
    let wide_dir = dir.join("heap-2097152");
    let wide_od_dir = wide_dir.join(NVIDIA_OD_SUBDIR);
    let wide_small_dir = wide_dir.join(NVIDIA_SMALL_SUBDIR);
    let wide_structured_dir = wide_dir.join(NVIDIA_STRUCTURED_SUBDIR);
    let wide_rt_counters_dir = wide_dir.join(RT_COUNTERS_SUBDIR);
    let wide_local_shadow_avg_dir = wide_dir.join(LOCAL_SHADOW_AVG_SUBDIR);
    let wide_road_sample_grad_dir = wide_dir.join(ROAD_SAMPLE_GRAD_SUBDIR);
    for file in files.values_mut() {
        let fname = file.path.file_name().expect("loaded from the folder");
        let path = wide_dir.join(fname);
        if path.is_file() {
            match load_checked(&path, bundled, manifest) {
                Ok((_, mut wide)) => {
                    wide.views.clone_from(&file.views);
                    wide.interface.clone_from(&file.interface);
                    wide.heap = file.heap;
                    if wide_od_dir.is_dir() {
                        let wide_od_path = wide_od_dir.join(fname);
                        if wide_od_path.is_file() {
                            match load_checked(&wide_od_path, bundled, manifest) {
                                Ok((_, mut od_file)) => {
                                    od_file.views.clone_from(&file.views);
                                    od_file.interface.clone_from(&file.interface);
                                    od_file.heap = file.heap;
                                    wide.od = Some(Box::new(od_file));
                                }
                                Err(why) => {
                                    refused += 1;
                                    tracing::warn!(
                                        file = %wide_od_path.display(),
                                        "wide nvidia-od shader replacement refused: {why}"
                                    );
                                }
                            }
                        }
                    }
                    if wide_small_dir.is_dir() {
                        let wide_small_path = wide_small_dir.join(fname);
                        if wide_small_path.is_file() {
                            match load_checked(&wide_small_path, bundled, manifest) {
                                Ok((_, mut small_file)) => {
                                    small_file.views.clone_from(&file.views);
                                    small_file.interface.clone_from(&file.interface);
                                    small_file.heap = file.heap;
                                    wide.small = Some(Box::new(small_file));
                                }
                                Err(why) => {
                                    refused += 1;
                                    tracing::warn!(
                                        file = %wide_small_path.display(),
                                        "wide nvidia-small shader replacement refused: {why}"
                                    );
                                }
                            }
                        }
                    }
                    if wide_structured_dir.is_dir() {
                        let wide_structured_path = wide_structured_dir.join(fname);
                        if wide_structured_path.is_file() {
                            match load_checked(&wide_structured_path, bundled, manifest) {
                                Ok((_, mut structured_file)) => {
                                    structured_file.views.clone_from(&file.views);
                                    structured_file.interface.clone_from(&file.interface);
                                    structured_file.heap = file.heap;
                                    wide.structured = Some(Box::new(structured_file));
                                }
                                Err(why) => {
                                    refused += 1;
                                    tracing::warn!(
                                        file = %wide_structured_path.display(),
                                        "wide nvidia-structured shader replacement refused: {why}"
                                    );
                                }
                            }
                        }
                    }
                    if wide_rt_counters_dir.is_dir() {
                        let wide_counters_path = wide_rt_counters_dir.join(fname);
                        if wide_counters_path.is_file() {
                            match load_checked(&wide_counters_path, bundled, manifest) {
                                Ok((_, mut counters_file)) => {
                                    counters_file.views.clone_from(&file.views);
                                    counters_file.interface.clone_from(&file.interface);
                                    counters_file.heap = file.heap;
                                    wide.rt_counters = Some(Box::new(counters_file));
                                }
                                Err(why) => {
                                    refused += 1;
                                    tracing::warn!(
                                        file = %wide_counters_path.display(),
                                        "wide rt-counters shader replacement refused: {why}"
                                    );
                                }
                            }
                        }
                    }
                    if wide_local_shadow_avg_dir.is_dir() {
                        let wide_avg_path = wide_local_shadow_avg_dir.join(fname);
                        if wide_avg_path.is_file() {
                            match load_checked(&wide_avg_path, bundled, manifest) {
                                Ok((_, mut avg_file)) => {
                                    avg_file.views.clone_from(&file.views);
                                    avg_file.interface.clone_from(&file.interface);
                                    avg_file.heap = file.heap;
                                    wide.local_shadow_avg = Some(Box::new(avg_file));
                                }
                                Err(why) => {
                                    refused += 1;
                                    tracing::warn!(
                                        file = %wide_avg_path.display(),
                                        "wide local-shadow-avg shader replacement refused: {why}"
                                    );
                                }
                            }
                        }
                    }
                    if wide_road_sample_grad_dir.is_dir() {
                        let wide_road_path = wide_road_sample_grad_dir.join(fname);
                        if wide_road_path.is_file() {
                            match load_checked(&wide_road_path, bundled, manifest) {
                                Ok((_, mut road_file)) => {
                                    road_file.views.clone_from(&file.views);
                                    road_file.interface.clone_from(&file.interface);
                                    road_file.heap = file.heap;
                                    wide.road_sample_grad = Some(Box::new(road_file));
                                }
                                Err(why) => {
                                    refused += 1;
                                    tracing::warn!(
                                        file = %wide_road_path.display(),
                                        "wide road-sample-grad shader replacement refused: {why}"
                                    );
                                }
                            }
                        }
                    }
                    if loop_bounds_enabled() {
                        let bounded = sidecar_build(LOOP_BOUNDS_SUBDIR, &wide_dir, &wide, bundled, manifest, &mut refused);
                        wide.loop_bounds = bounded;
                    }
                    if list_words_enabled() {
                        let listed = list_words_build(&wide_dir, dir, &wide, bundled, manifest, &mut refused);
                        wide.list_words = listed;
                    }
                    if short_wind_enabled() {
                        let short = sidecar_build(SHORT_WIND_SUBDIR, &wide_dir, &wide, bundled, manifest, &mut refused);
                        wide.short_wind = short;
                    }
                    if short_chain().any() {
                        let short = sidecar_build(SHORT_CHAIN_SUBDIR, &wide_dir, &wide, bundled, manifest, &mut refused);
                        wide.short_chain = short;
                    }
                    if crate::group_vote::enabled() {
                        let mut votes = sidecar_build(GROUP_VOTE_SUBDIR, &wide_dir, &wide, bundled, manifest, &mut refused);
                        if let Some(v) = votes.as_mut() {
                            v.vote = true;
                        }
                        wide.group_vote = votes;
                    }
                    if pair_halves_asked() {
                        attach_pairs(&wide_dir, &mut wide, bundled, manifest, &mut refused);
                    }
                    file.wide = Some(Box::new(wide));
                }
                Err(why) => {
                    refused += 1;
                    tracing::warn!(file = %path.display(), "wide shader replacement refused: {why}");
                }
            }
        }
    }
    // Attach optional Intel committed-guard sidecars from `intel/<file>` (and
    // `intel/heap-2097152/<file>` for 2M-slot heaps).
    let intel_dir = dir.join("intel");
    let intel_wide_dir = intel_dir.join("heap-2097152");
    if intel_dir.is_dir() {
        for base in files.values_mut() {
            let Some(fname) = base.path.file_name() else {
                continue;
            };
            let intel_path = intel_dir.join(fname);
            if !intel_path.is_file() {
                continue;
            }
            match load_checked(&intel_path, bundled, manifest) {
                Ok((_, mut intel_file)) => {
                    intel_file.views.clone_from(&base.views);
                    intel_file.interface.clone_from(&base.interface);
                    intel_file.heap = base.heap;
                    if intel_wide_dir.is_dir() {
                        let intel_wide_path = intel_wide_dir.join(fname);
                        if intel_wide_path.is_file() {
                            match load_checked(&intel_wide_path, bundled, manifest) {
                                Ok((_, mut wide_file)) => {
                                    wide_file.views.clone_from(&base.views);
                                    wide_file.interface.clone_from(&base.interface);
                                    wide_file.heap = base.heap;
                                    intel_file.wide = Some(Box::new(wide_file));
                                }
                                Err(why) => {
                                    refused += 1;
                                    tracing::warn!(
                                        file = %intel_wide_path.display(),
                                        "Intel wide shader replacement refused: {why}"
                                    );
                                }
                            }
                        }
                    }
                    base.intel = Some(Box::new(intel_file));
                }
                Err(why) => {
                    refused += 1;
                    tracing::warn!(
                        file = %intel_path.display(),
                        "Intel shader replacement refused: {why}"
                    );
                }
            }
        }
    }
    // Optional opt-in candidate overlay from `candidates/` (and `candidates/heap-2097152/`),
    // enabled only when `XIAOHU_REPLACE_CANDIDATES=1` (default off).
    let mut candidates_loaded = 0usize;
    if include_candidates {
        let cand_dir = dir.join(CANDIDATES_SUBDIR);
        if cand_dir.is_dir() {
            match read_with_candidates_checked(&cand_dir, false, bundled, manifest) {
                Ok(cand_files) => {
                    candidates_loaded = cand_files.len();
                    for (k, v) in cand_files {
                        files.insert(k, v);
                    }
                }
                Err(why) => {
                    tracing::warn!(
                        folder = %cand_dir.display(),
                        "XIAOHU_REPLACE_CANDIDATES=1: could not read candidates folder: {why}"
                    );
                }
            }
        } else {
            tracing::warn!(
                folder = %cand_dir.display(),
                "XIAOHU_REPLACE_CANDIDATES=1 requested, but no candidates subfolder exists"
            );
        }
    }
    if let Some(m) = manifest
        && dir == m.root
    {
        let missing = m
            .entries
            .iter()
            .filter(|(rel, _)| !m.root.join(rel).is_file())
            .count();
        if missing > 0 {
            tracing::warn!(
                folder = %dir.display(),
                expected = m.entries.len(),
                missing,
                refused,
                "shader replacements: folder is missing {missing} file(s) from this build's manifest (XIAOHU_SHADER_REPLACE_MATCH)"
            );
        } else {
            tracing::info!(
                folder = %dir.display(),
                expected = m.entries.len(),
                refused,
                "shader replacements: verified against this build's manifest (XIAOHU_SHADER_REPLACE_MATCH)"
            );
        }
    }
    REFUSED.fetch_add(refused, Relaxed);
    let with_rt_counters = files.values().filter(|f| f.rt_counters.is_some()).count();
    let rt_counters_on = rt_counters_enabled();
    tracing::info!(
        folder = %dir.display(),
        usable = files.len(),
        with_structure_views = files.values().filter(|f| !f.views.is_empty()).count(),
        with_interface = files.values().filter(|f| f.interface.is_some()).count(),
        with_od = files.values().filter(|f| f.od.is_some()).count(),
        with_small = files.values().filter(|f| f.small.is_some()).count(),
        with_structured = files.values().filter(|f| f.structured.is_some()).count(),
        with_rt_counters,
        rt_counters = rt_counters_on,
        with_wide = files.values().filter(|f| f.wide.is_some()).count(),
        candidates = include_candidates,
        candidates_loaded,
        hw_rt = xiaohu_shader::emit::hw_rt(),
        refused,
        "shader replacements: folder read"
    );
    if rt_counters_on && with_rt_counters == 0 {
        tracing::warn!(
            folder = %dir.display(),
            "XIAOHU_RT_COUNTERS=1 requested, but no rt-counters sidecars were found; RT replacement counters stay off"
        );
    }
    if let Some(why) = nothing_usable(files.len(), &names) {
        tracing::warn!(folder = %dir.display(), "shader replacements: {why}");
    }
    Ok(files)
}

fn compact(
    files: HashMap<(String, &'static str), File>,
) -> HashMap<(ReplacementHash, &'static str), File> {
    files
        .into_iter()
        .map(|((hash, stage), file)| {
            let hash =
                ReplacementHash::parse(&hash).expect("key() validated the replacement hash");
            ((hash, stage), file)
        })
        .collect()
}

/// The file names of `paths` (those that are not valid Unicode left out).
fn file_names(paths: &[PathBuf]) -> Vec<String> {
    paths.iter().filter_map(|p| p.file_name()?.to_str().map(str::to_owned)).collect()
}

/// Whether `name` is an HLSL source, by its extension in any case.
fn is_hlsl(name: &str) -> bool {
    Path::new(name).extension().is_some_and(|e| e.eq_ignore_ascii_case("hlsl"))
}

/// Why a folder that gave no usable replacement deserves a warning: every
/// program then runs as translated, and the ray tracing programs among them
/// (the distant shadow traces, the shadow rays, the VBuffer trace) walk the
/// console's own structures, which nothing builds under host ray tracing, so
/// their effects silently miss (`rt::walks_unbuilt`). The usual cause is
/// naming the HLSL sources (`shaders\replace`) in place of the compiled
/// folder the build writes (`target\shader-replace`). `None` when something
/// is usable.
fn nothing_usable(usable: usize, names: &[String]) -> Option<String> {
    if usable > 0 {
        return None;
    }
    let sources = names.iter().filter(|n| is_hlsl(n)).count();
    Some(if sources > 0 {
        format!(
            "no usable replacement: the folder holds {sources} HLSL sources (.hlsl), not compiled .dxil files; \
             name the compiled folder the build writes (target\\shader-replace, or bin\\shader-replace in the \
             package). Without them ray traced shadows and reflections are missing"
        )
    } else {
        "no usable replacement in the folder: every program runs as translated, and ray traced shadows and \
         reflections are missing (XIAOHU_SHADER_REPLACE=0 is the way to run without them on purpose)"
            .to_owned()
    })
}

#[cfg(test)]
#[test]
fn a_folder_of_sources_or_of_nothing_is_warned_about_and_a_usable_one_is_not() {
    let names = |list: &[&str]| list.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
    let sources = names(&["002e93a6cc2aa355.compute.hlsl", "002e93a6cc2aa355.compute.views"]);
    assert!(nothing_usable(0, &sources).is_some_and(|w| w.contains("1 HLSL sources") && w.contains("target\\shader-replace")));
    assert!(nothing_usable(0, &names(&[])).is_some_and(|w| w.contains("no usable replacement in the folder")));
    assert_eq!(nothing_usable(85, &sources), None);
    // Any case of the extension.
    assert!(nothing_usable(0, &names(&["002E93A6CC2AA355.COMPUTE.HLSL"])).is_some_and(|w| w.contains("1 HLSL sources")));
}

#[cfg(test)]
#[test]
fn a_folder_of_hlsl_sources_reads_as_nothing_usable_and_its_names_give_the_hint() {
    let dir = std::env::temp_dir().join(format!("xiaohu-shader-replace-sources-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["002e93a6cc2aa355.compute.hlsl", "02737aba304c298a.compute.HLSL", "002e93a6cc2aa355.compute.views"] {
        std::fs::write(dir.join(name), b"// source, not a container").unwrap();
    }
    let files = read(&dir).expect("a readable folder");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).collect();
    paths.sort();
    let warning = nothing_usable(files.len(), &file_names(&paths));
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(files.is_empty());
    assert!(warning.is_some_and(|w| w.contains("2 HLSL sources") && w.contains("target\\shader-replace")));
}
/// The (hash, stage name, stage) a file of the folder is for, by its name:
/// `<16 lower-case hex digits>.<stage><suffix>`.
fn key(name: &str, suffix: &str) -> Option<(String, &'static str, ShaderKind)> {
    name.strip_suffix(suffix)
        .and_then(|stem| stem.split_once('.'))
        .filter(|(hash, _)| ReplacementHash::parse(hash).is_some())
        .and_then(|(hash, stage)| STAGES.iter().find(|s| s.0 == stage).map(|s| (hash.to_owned(), s.0, s.1)))
}

/// The structure views a `.views` file declares: one per line, `<k> <root
/// parameter> <dword>` (decimal; `#` begins a comment), `k` below
/// `RTAS_VIEWS` and each at most once, the dword a multiple of 8 (a view
/// descriptor is 32 bytes), optionally followed by the word `positions`
/// ([`View`]); and a line `heap` for a replacement that also picks
/// structures from the view heap. Whether it has that line.
fn views_checked(
    path: &Path,
    manifest: Option<ExpectedManifest<'_>>,
) -> Result<(Vec<View>, bool), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("unreadable: {e}"))?;
    if let Some(m) = manifest {
        m.verify(path, &bytes)?;
    }
    let text = String::from_utf8(bytes).map_err(|e| format!("not UTF-8: {e}"))?;
    let mut views: Vec<View> = Vec::new();
    let mut heap = false;
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        if line == "heap" {
            heap = true;
            continue;
        }
        let bad =
            |what: &str| format!("line {}: {what} (a line is `<k> <root parameter> <dword>` [positions])", n + 1);
        let mut words: Vec<&str> = line.split_whitespace().collect();
        let positions = words.len() == 4 && words[3] == "positions";
        if positions {
            words.pop();
        }
        let words: Vec<u32> = words
            .into_iter()
            .map(str::parse)
            .collect::<Result<_, _>>()
            .map_err(|_| bad("not three decimal numbers"))?;
        let &[k, slot, dword] = words.as_slice() else {
            return Err(bad("not three numbers"));
        };
        if k >= u32::from(RTAS_VIEWS) {
            return Err(bad(&format!("structure view {k}: there are {RTAS_VIEWS} (t{SLOT_RTAS}..)")));
        }
        let slot = u8::try_from(slot).map_err(|_| bad(&format!("root parameter {slot}")))?;
        if dword % 8 != 0 {
            return Err(bad(&format!("dword {dword} is not the start of a descriptor (a multiple of 8)")));
        }
        if views.iter().any(|v| u32::from(v.k) == k) {
            return Err(bad(&format!("structure view {k} declared twice")));
        }
        views.push(View { k: k as u8, slot, dword, positions });
    }
    if views.is_empty() {
        return Err("it declares no structure view".to_owned());
    }
    Ok((views, heap))
}

/// What an `.interface` file declares ([`Interface`]).
fn read_interface_checked(
    path: &Path,
    manifest: Option<ExpectedManifest<'_>>,
) -> Result<Interface, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("unreadable: {e}"))?;
    if let Some(m) = manifest {
        m.verify(path, &bytes)?;
    }
    let text = String::from_utf8(bytes).map_err(|e| format!("not UTF-8: {e}"))?;
    let mut f = Interface::default();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let bad = |what: &str| format!("line {}: {what}", n + 1);
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            ["user", index, "group-base"] => {
                let index = index.parse().map_err(|_| bad("not a decimal user-data dword"))?;
                if f.group_base.replace(index).is_some() {
                    return Err(bad("the group base declared twice"));
                }
            }
            ["strides"] => f.strides = true,
            ["sampler", at, w @ ..] if (4..=5).contains(&w.len()) => {
                let at: usize = at.parse().map_err(|_| bad("not a decimal sampler number"))?;
                if at != f.samplers.len() {
                    return Err(bad(&format!("sampler {at} where s{} comes next", f.samplers.len())));
                }
                let compare = match w.get(4) {
                    None => false,
                    Some(&"compare") => true,
                    Some(_) => return Err(bad("the word after the sampler's four is not `compare`")),
                };
                let mut words = [0u32; 4];
                for (k, word) in w[..4].iter().enumerate() {
                    words[k] = u32::from_str_radix(word.trim_start_matches("0x"), 16)
                        .map_err(|_| bad("a sampler word that is not hex"))?;
                }
                f.samplers.push((words, compare));
            }
            _ => {
                return Err(bad(
                    "not `user <index> group-base`, `strides` or `sampler <n> <four hex words> [compare]`",
                ));
            }
        }
    }
    Ok(f)
}

/// Returns whether a custom file needed an in-memory digest repair.
fn check_digest(bytes: &mut [u8], bundled: bool) -> Result<bool, String> {
    let digest = xiaohu_shader::emit::container_digest(bytes);
    let stored = bytes.get_mut(4..20).ok_or("missing DXIL digest")?;
    if stored == digest {
        return Ok(false);
    }
    if bundled {
        return Err("invalid DXIL digest, restore shader-replace from the matching release".to_owned());
    }
    stored.copy_from_slice(&digest);
    Ok(true)
}

/// A file of the folder: its key (hash, stage) and contents, or why it is
/// refused.
fn load_checked(
    path: &Path,
    bundled: bool,
    manifest: Option<ExpectedManifest<'_>>,
) -> Result<((String, &'static str), File), String> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let Some((hash, stage, kind)) = key(name, ".dxil") else {
        return Err(
            "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.dxil (or .views, a declaration)".to_owned()
        );
    };
    let mut bytes = std::fs::read(path).map_err(|e| format!("unreadable: {e}"))?;
    if let Some(m) = manifest {
        m.verify(path, &bytes)?;
    }
    let c = Container::parse(&bytes).map_err(|e| format!("its container does not parse ({e})"))?;
    if c.size != bytes.len() {
        return Err(format!("{} bytes, its container {}", bytes.len(), c.size));
    }
    let part = c.part(FourCC::DXIL).ok_or("a container without a DXIL part")?;
    let program = DxilProgram::parse(part.data).map_err(|e| format!("its DXIL part does not parse: {e}"))?;
    if program.kind != kind {
        return Err(format!("a {:?} program, named {stage}", program.kind));
    }
    if c.part(FourCC::RTS0).is_some() {
        return Err("it has a root signature of its own (RTS0); the host's is made from the translation".to_owned());
    }
    let bindings = bindings(&c)?;
    let digest_set = check_digest(&mut bytes, bundled)?;
    let file = File {
        path: path.to_owned(),
        bytes,
        digest_set,
        bindings,
        views: Vec::new(),
        heap: false,
        interface: None,
        od: None,
        small: None,
        structured: None,
        rt_counters: None,
        local_shadow_avg: None,
        road_sample_grad: None,
        loop_bounds: None,
        list_words: None,
        words: None,
        short_wind: None,
        short_chain: None,
        group_vote: None,
        vote: false,
        pair_halves: None,
        wide: None,
        intel: None,
    };
    Ok(((hash, stage), file))
}

/// The resources a container binds by register (`PSV0`: the runtime
/// info's size and the info, the resource count, the record size, the
/// records, each starting type, space, lower and upper register, from
/// version 1 (24-byte records) then the resource kind and flags).
fn bindings(c: &Container) -> Result<Vec<Binding>, String> {
    let psv = c.part(FourCC::PSV0).ok_or("no PSV0 part: its bindings cannot be checked")?.data;
    psv_bindings(psv)
}

fn psv_bindings(psv: &[u8]) -> Result<Vec<Binding>, String> {
    let word = |at: usize| {
        psv.get(at..at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().expect("4 bytes")))
            .ok_or_else(|| "a PSV0 part cut short".to_owned())
    };
    let info = word(0)? as usize;
    let count = word(4 + info)? as usize;
    if count == 0 {
        return Ok(Vec::new());
    }
    let stride = word(8 + info)? as usize;
    if stride < 16 {
        return Err(format!("PSV0 resource records of {stride} bytes"));
    }
    // The last record must include even the fields the host does not read.
    if count > psv.len().saturating_sub(12 + info) / stride {
        return Err("PSV0 resource table extends past the part".to_owned());
    }
    (0..count)
        .map(|i| {
            let at = 12 + info + i * stride;
            Ok(Binding {
                kind: word(at)?,
                space: word(at + 4)?,
                lower: word(at + 8)?,
                upper: word(at + 12)?,
                structure: stride >= 24 && word(at + 16)? == KIND_STRUCTURE,
            })
        })
        .collect()
}

/// Whether the host's root signature declares register `register` of
/// binding `b`'s kind for a stage translated as `host`
/// (`pipeline::host::HostPipeline::new`): user data as root constants at
/// `b0 space0`, root views at `b/t/u<root parameter> space1` (SRVs and UAVs
/// are raw views or, the layer's own, root descriptors), immediate samplers
/// at `s<n> space0`. A structure binds only at a host structure's slot
/// (`t<SLOT_RTAS + k>`), and nothing else does.
fn declared(host: &HostShader, b: &Binding, register: u32) -> bool {
    let root = |slots: &[u8]| b.space == ROOT_CBV_SPACE && u8::try_from(register).is_ok_and(|r| slots.contains(&r));
    match b.kind {
        2 => {
            (b.space == USER_DATA_SPACE && register == 0 && host.user_data_dwords() > 0) || root(&host.root_cbvs)
        }
        4 => root(&host.root_srvs) && u8::try_from(register).is_ok_and(is_rtas_slot) == b.structure,
        7 => root(&host.root_uavs),
        1 => b.space == SAMPLER_SPACE && (register as usize) < host.static_samplers.len(),
        _ => false,
    }
}

/// What the host declares for a stage translated as `host`, for the log.
fn interface(host: &HostShader) -> String {
    let slots = |s: &[u8]| s.iter().map(u8::to_string).collect::<Vec<_>>().join(",");
    let user = host
        .user_data
        .iter()
        .map(|u| format!("{}:{}/{:?}/{}", u.index, u.slot, u.root, u.dword))
        .collect::<Vec<_>>()
        .join(" ");
    let (structures, raw): (Vec<u8>, Vec<u8>) = host.root_srvs.iter().partition(|&&s| is_rtas_slot(s));
    format!(
        "user data b0 space0 {} dwords [dword:root parameter/type/dword {user}]; root CBVs b space1 [{}]; raw SRVs t \
         space1 [{}]; structures t space1 [{}]; raw UAVs u space1 [{}]; immediate samplers s0..s{} space0",
        host.user_data_dwords(),
        slots(&host.root_cbvs),
        slots(&raw),
        slots(&structures),
        slots(&host.root_uavs),
        host.static_samplers.len() as i64 - 1,
    )
}

/// The declared structure views, for the log: `t<slot>=<root parameter>/<dword>`, and
/// `+positions` for one declared with them.
fn views_text(views: &[View]) -> String {
    if views.is_empty() {
        return "none declared".to_owned();
    }
    let positions = |v: &View| {
        if v.positions {
            format!("+positions(u{},u{})", crate::rt::SLOT_INSTANCES + v.k, crate::rt::SLOT_POOL)
        } else {
            String::new()
        }
    };
    views
        .iter()
        .map(|v| format!("t{}={}/{}{}", SLOT_RTAS + v.k, v.slot, v.dword, positions(v)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether a container binds the positions' pool (`u<SLOT_POOL> space1`).
fn reads_positions(file: &File) -> bool {
    file.bindings.iter().any(|b| {
        b.kind == 7 && b.space == ROOT_CBV_SPACE && (b.lower..=b.upper).contains(&u32::from(crate::rt::SLOT_POOL))
    })
}

/// vkd3d-proton's hash of a shader (`vkd3d_shader_hash`, FNV-1 over the
/// bytes): the name of its dumps (`VKD3D_SHADER_DUMP_PATH`).
fn fnv1(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| h.wrapping_mul(0x0000_0100_0000_01b3) ^ u64::from(b))
}

/// `host` with the structure views `views` declared as the translation of a
/// substituted walk declares them (`emit::sites`): root SRV `SLOT_RTAS + k`,
/// and a user-data dword of kind `USER_RTAS + k` naming the view's table and
/// dword, at the first dword after the translation's last (so the root
/// constants, `user_data_dwords`, cover it).
///
/// Any generic-lifter `USER_RTAS` / `SLOT_RTAS` entries from the discarded
/// translation are cleared first when `views` is non-empty so that the
/// replacement's own `.views` slot order always wins without false conflicts.
fn with_views(host: &HostShader, views: &[View]) -> Result<HostShader, String> {
    // Avoid cloning the potentially large translated DXIL buffer, which `apply`
    // immediately overwrites with `file.bytes`.
    let mut with = HostShader {
        stage: host.stage,
        dxil: Vec::new(),
        user_data: host.user_data.clone(),
        samplers: host.samplers.clone(),
        static_samplers: host.static_samplers.clone(),
        root_cbvs: host.root_cbvs.clone(),
        root_srvs: host.root_srvs.clone(),
        root_uavs: host.root_uavs.clone(),
        root_indexed_views: host.root_indexed_views.clone(),
        half_views: host.half_views.clone(),
        half_accesses: host.half_accesses,
        lds_meetings: host.lds_meetings,
        constant_reads: host.constant_reads.clone(),
        slot_views: host.slot_views.clone(),
        packed_shifts: false,
        promoted_cbvs: Vec::new(),
        promoted_srvs: Vec::new(),
    };
    if !views.is_empty() {
        let rtas_end = USER_RTAS + u32::from(RTAS_VIEWS);
        with.user_data.retain(|u| {
            !matches!(
                u.root,
                RootType::Other(n) if (USER_RTAS..rtas_end).contains(&n) || n == USER_RTAS_HEAP
            )
        });
        with.root_srvs.retain(|&s| !is_rtas_slot(s));
    }
    for v in views {
        let root = RootType::Other(USER_RTAS + u32::from(v.k));
        let index = with.user_data.iter().map(|u| u.index + 1).max().unwrap_or(0);
        with.user_data.push(UserData { index, slot: v.slot, root, dword: v.dword });
        let slot = SLOT_RTAS + v.k;
        if !with.root_srvs.contains(&slot) {
            with.root_srvs.push(slot);
        }
        if v.positions {
            for slot in [crate::rt::SLOT_INSTANCES + v.k, crate::rt::SLOT_POOL, SLOT_RT_COUNTS] {
                if !with.root_uavs.contains(&slot) {
                    with.root_uavs.push(slot);
                }
            }
        }
    }
    Ok(with)
}

/// Whether `build` of program `hash` reads the host's zero (`USER_ZERO`) and the translation,
/// whose root constants are `user_data`, has none: the dword lies past the constants then, and
/// the row picked with it gives any tables, or none. The loader goes by the PC's first card
/// ([`native_adapter_info`]) and the translator by the card the device is on and its switch, so
/// the two can differ. Every pixel and mesh program with a `portable/` build reads the zero in
/// its ordinary one; compute programs have none.
fn misses_host_zero(hash: &str, stage: &str, build: MakerBuild, user_data: &[UserData]) -> bool {
    build == MakerBuild::Ordinary
        && stage != "compute"
        && AMD_SAFE.iter().any(|s| s.0 == hash && s.1)
        && !user_data.iter().any(|u| u.root == RootType::Other(USER_ZERO))
}

/// Whether `file` is a build loaded from `group-vote/`.
fn is_vote_build(file: &File) -> bool {
    file.vote
}

/// Puts the replacement for program `hash` of `stage`, if the folder has a
/// usable one, in place of `host`'s code, with the structure views it
/// declares added to the interface. The file's path when it did.
///
/// `console_layout`: whether `host` was translated with its user data at the
/// console layout's places (`xiaohu_shader::emit::with_console_layout`), where
/// the replacement's code reads them. While a switch moves user data
/// (`xiaohu_shader::emit::moves_user_data`) a translation that was not is
/// refused here, loudly: a replacement given the moved places reads other
/// dwords than it means.
///
/// RT replacements (`.views` / `heap` / `RaytracingAccelerationStructure`) are
/// applied only when hardware ray tracing is enabled (`xiaohu_shader::emit::hw_rt()`).
pub fn apply(hash: &str, stage: &str, host: &mut HostShader, console_layout: bool) -> Option<&'static Path> {
    let mut file = active_file(hash, stage, true)?;
    if file.is_rt() && !xiaohu_shader::emit::hw_rt() {
        return None;
    }
    if !console_layout && xiaohu_shader::emit::moves_user_data() {
        REFUSED.fetch_add(1, Relaxed);
        tracing::warn!(
            hash,
            stage,
            "shader replacement refused: its translation moved the user data off the console layout's places \
             (XIAOHU_USER_DATA_DENSE or another layout switch), which its code reads; the translation is used"
        );
        return None;
    }
    let mut with = match with_views(host, &file.views) {
        Ok(with) => with,
        Err(why) => {
            REFUSED.fetch_add(1, Relaxed);
            tracing::warn!(
                hash,
                stage,
                file = %file.path.display(),
                "shader replacement refused: {why}; the translation is used"
            );
            return None;
        }
    };
    if let Some(words) = &file.words
        && let Err(why) = words.add_to(stage, &mut with.user_data)
    {
        // The ordinary build beside it reads the lists itself.
        tracing::warn!(
            hash,
            stage,
            file = %file.path.display(),
            "list-words shader replacement not used: {why}; the ordinary replacement is used"
        );
        file = self::file(hash, stage)?;
    }
    let undeclared = file.bindings.iter().find_map(|b| {
        let unbounded = b.upper < b.lower || b.upper - b.lower >= 256;
        (unbounded || (b.lower..=b.upper).any(|r| !declared(&with, b, r))).then_some(b)
    });
    if let Some(b) = undeclared {
        REFUSED.fetch_add(1, Relaxed);
        tracing::warn!(
            hash,
            stage,
            file = %file.path.display(),
            "shader replacement refused: it binds {b}, which the host does not declare for this program (it \
             declares: {}); the translation is used",
            interface(&with)
        );
        return None;
    }
    if misses_host_zero(hash, stage, maker_choice(hash), &with.user_data) {
        REFUSED.fetch_add(1, Relaxed);
        tracing::warn!(
            hash,
            stage,
            file = %file.path.display(),
            "shader replacement refused: it adds the host's zero to the rows of its root constants, and this \
             translation declares none (XIAOHU_NVIDIA_USER_ZERO=0, or the game runs on another maker's card than \
             the first one of this PC); the translation is used"
        );
        return None;
    }
    *host = with;
    host.dxil = file.bytes.clone();
    // A build whose groups vote takes the vote's switch in the dword of the host's zero.
    if is_vote_build(file) {
        crate::group_vote::carry(hash, &mut host.user_data);
    }
    // The replacement's own code says how it reads its views: no place is
    // shown an unsigned twin for it (`crate::halves`).
    host.half_views.clear();
    host.half_accesses = 0;
    // And it takes every entry of its tables as a view's slot alone: none
    // is named by its bytes' place for it (`xiaohu_shader::emit::BYTES_IN_HEAP`).
    host.slot_views = host
        .user_data
        .iter()
        .filter(|u| u.root == RootType::Table)
        .map(|u| (u.slot, xiaohu_shader::emit::EVERY_ENTRY))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    // (nor are the translation's meetings its)
    host.lds_meetings = [0; 2];
    REPLACED.fetch_add(1, Relaxed);
    if file.heap {
        let mut heap = HEAP.lock().unwrap_or_else(|e| e.into_inner());
        let hash = ReplacementHash::parse(hash).expect("entry validated the replacement hash");
        if !heap.contains(&hash) {
            heap.push(hash);
        }
        HAS_HEAP.store(true, Release);
    }
    tracing::info!(
        hash,
        stage,
        file = %file.path.display(),
        size = file.bytes.len(),
        blake3 = %&blake3::hash(&file.bytes).to_hex()[..16],
        vkd3d_hash = format_args!("{:016x}", fnv1(&file.bytes)),
        digest = if file.digest_set { "set (the file's did not match)" } else { "kept" },
        structure_views = %views_text(&file.views),
        heap_structures = file.heap,
        positions = if reads_positions(file) { "read" } else { "not read" },
        interface = %interface(host),
        "shader replaced"
    );
    Some(&file.path)
}

/// Program `hash` of `stage` does not translate: said if the folder has a
/// replacement for it, which then is not used.
pub fn untranslated(hash: &str, stage: &str) {
    let Some(file) = active_file(hash, stage, true) else {
        return;
    };
    if file.is_rt() && !xiaohu_shader::emit::hw_rt() {
        return;
    }
    if file.interface.is_some() {
        // Its interface from the layout was refused: said there.
        return;
    }
    UNTRANSLATED.fetch_add(1, Relaxed);
    tracing::warn!(
        hash,
        stage,
        file = %file.path.display(),
        "shader replacement not used: the program does not translate, and its binding interface comes from the \
         translation"
    );
}

/// For program `hash` of `stage`, which does not translate, the interface
/// its replacement's `.interface` file asks for, if the folder has both: what
/// [`apply`] then puts the replacement in. Made from the console layout
/// `native`, as the translation binds the same parameters:
/// - user data for each `Constants` and `Table` parameter: dword `d` of the
///   parameter at index `user_data + d` (a parameter's ranges share it);
/// - the table lists `t<SLOT_TABLES>` when a table holds views;
/// - root descriptors (`Descriptor` parameters) as root views `b`, `t` or
///   `u<root parameter> space1` by the kind the used-resource list gives (a
///   root UAV gets no bias dword: the replacement reads it from its start);
/// - what the file adds ([`Interface`]).
///
/// A program with a spilled user-data table is refused (its parameters'
/// dwords are not where the layout says), as is a layout parameter of another
/// kind.
pub fn without_translation(hash: &str, stage: &str, native: &NativeProgram) -> Option<HostShader> {
    let file = active_file(hash, stage, true)?;
    if file.is_rt() && !xiaohu_shader::emit::hw_rt() {
        return None;
    }
    let f = file.interface.as_ref()?;
    let refuse = |why: String| {
        REFUSED.fetch_add(1, Relaxed);
        tracing::warn!(hash, stage, file = %file.path.display(), "shader replacement refused: {why}");
        None
    };
    if xiaohu_shader::spill::is_spilled(native) {
        return refuse("the program does not translate and has a spilled user-data table".to_owned());
    }
    let mut host = HostShader {
        stage: native.stage,
        dxil: Vec::new(),
        user_data: Vec::new(),
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        root_indexed_views: Vec::new(),
        half_views: Vec::new(),
        half_accesses: 0,
        lds_meetings: [0; 2],
        constant_reads: Vec::new(),
        slot_views: Vec::new(),
        packed_shifts: false,
        promoted_cbvs: Vec::new(),
        promoted_srvs: Vec::new(),
    };
    for p in &native.layout {
        match p.root {
            RootType::Constants | RootType::Table => {
                for dword in 0..p.sgprs.max(1) {
                    let index = u32::from(p.user_data) + dword;
                    if !host.user_data.iter().any(|u| u.index == index) {
                        host.user_data.push(UserData { index, slot: p.slot, root: p.root, dword });
                    }
                }
            }
            RootType::Descriptor => {
                let kinds: Vec<ResourceType> =
                    native.used.iter().filter(|u| u.slot == p.slot && u.root == p.root).map(|u| u.kind).collect();
                let list = match kinds.first() {
                    Some(ResourceType::Cbv) => &mut host.root_cbvs,
                    Some(ResourceType::Srv) => &mut host.root_srvs,
                    Some(ResourceType::Uav) => &mut host.root_uavs,
                    _ => return refuse(format!("root descriptor parameter {} is read as {kinds:?}", p.slot)),
                };
                if !list.contains(&p.slot) {
                    list.push(p.slot);
                }
            }
            RootType::ImmediateSampler | RootType::ResourceHeap | RootType::SamplerHeap => {}
            RootType::Other(n) => return refuse(format!("a layout parameter of kind {n}")),
        }
    }
    let views_in_tables =
        native.used.iter().any(|u| u.root == RootType::Table && !matches!(u.kind, ResourceType::Sampler));
    if views_in_tables {
        host.root_srvs.push(SLOT_TABLES);
    }
    if f.strides {
        host.root_srvs.push(SLOT_STRIDES);
    }
    // The bytes each raw buffer view of the heap begins early by, as the
    // translation binds them for a program that reads views from tables or
    // the heap.
    if views_in_tables || f.strides {
        host.root_srvs.push(SLOT_SHIFTS);
    }
    if let Some(index) = f.group_base {
        if host.user_data.iter().any(|u| u.index == index) {
            return refuse(format!("user-data dword {index} is the layout's and the group base's"));
        }
        host.user_data.push(UserData { index, slot: 0, root: RootType::Other(USER_GROUP_BASE), dword: 0 });
    }
    for &(words, compare) in &f.samplers {
        let mut s = StaticSampler::from_words(words);
        if compare {
            s.filter |= 0x80;
        }
        host.samplers.push(words);
        host.static_samplers.push(s);
    }
    host.user_data.sort_by_key(|u| u.index);
    WITHOUT.fetch_add(1, Relaxed);
    tracing::debug!(
        hash,
        stage,
        file = %file.path.display(),
        interface = %interface(&host),
        "shader replacement: the program does not translate, the replacement's interface is made from the console \
         layout and its .interface file"
    );
    Some(host)
}

/// Whether the replacement in use for program `hash` picks structures from
/// the view heap (its `.views` file's `heap` line).
pub fn heap_structures(hash: &str) -> bool {
    if !HAS_HEAP.load(Acquire) {
        return false;
    }
    ReplacementHash::parse(hash).is_some_and(|hash| {
        HEAP.lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&hash)
    })
}

fn hash_files_with_resolver<'a>(
    map: &'a HashMap<(ReplacementHash, &'static str), File>,
    hw_rt: bool,
    mut resolve: impl FnMut(&str, &str, &'a File) -> Option<&'a File>,
) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(b"xiaohu-shader-replace-digest-v2\0");
    h.update(&[u8::from(hw_rt)]);
    let mut entries: Vec<(&(ReplacementHash, &'static str), &File)> = map.iter().collect();
    entries.sort_unstable_by(|a, b| a.0.cmp(b.0));
    for ((hash, stage), base) in entries {
        let hex = format!("{:016x}", hash.0);
        let Some(file) = resolve(&hex, stage, base) else {
            continue;
        };
        if file.is_rt() && !hw_rt {
            continue;
        }
        h.update(hex.as_bytes());
        h.update(b":");
        h.update(stage.as_bytes());
        h.update(b"\0");
        h.update(&(file.bytes.len() as u64).to_le_bytes());
        h.update(&file.bytes);
        h.update(&[u8::from(file.heap), u8::from(file.interface.is_some())]);
        if let Some(words) = &file.words {
            h.update(format!("{words:?}").as_bytes());
        }
        h.update(&(file.views.len() as u32).to_le_bytes());
        for v in &file.views {
            h.update(&[v.k, v.slot, u8::from(v.positions)]);
            h.update(&v.dword.to_le_bytes());
        }
        if let Some(iface) = &file.interface {
            h.update(&[u8::from(iface.group_base.is_some()), u8::from(iface.strides)]);
            if let Some(gb) = iface.group_base {
                h.update(&gb.to_le_bytes());
            }
            h.update(&(iface.samplers.len() as u32).to_le_bytes());
            for &(words, compare) in &iface.samplers {
                for w in words {
                    h.update(&w.to_le_bytes());
                }
                h.update(&[u8::from(compare)]);
            }
        }
    }
    *h.finalize().as_bytes()
}

/// Picks one of a replacement's builds by hash and stage ([`resolve_file`]).
type Resolve = for<'a> fn(&str, &str, &'a File, bool) -> Option<&'a File>;

fn hash_files_with_guard(
    map: &HashMap<(ReplacementHash, &'static str), File>,
    hw_rt: bool,
    guard: bool,
    resolve: Resolve,
) -> [u8; 32] {
    hash_files_with_resolver(map, hw_rt, |hash, stage, base| {
        let base = host_build(hash, base, guard)?;
        let variant = select_heap_variant(base)?;
        resolve(hash, stage, variant, false)
    })
}

fn hash_files(map: &HashMap<(ReplacementHash, &'static str), File>, hw_rt: bool) -> [u8; 32] {
    hash_files_with_guard(map, hw_rt, committed_guard(), resolve_file)
}

/// Deterministic 32-byte digest of all active replacement shaders for a given
/// `hw_rt` mode and explicit committed-hit guard choice (used by offline
/// `shader-key` before `Host::create()` has populated live vendor flags).
///
/// As if the programs of [`HALF_TILES`] still ran as replaced: the key says whether a player's
/// shaders are prepared, and for these few, made anew by a worker at the next start, nobody is
/// asked to prepare all of them again. No pipeline is found by this key; those found by
/// [`digest`] see the difference.
pub fn digest_for_hw_rt_with_guard(hw_rt: bool, guard: bool) -> [u8; 32] {
    let _ = open();
    crate::descriptor::host::probe_view_limit();
    hash_files_with_guard(files(), hw_rt, guard, resolve_kept_file)
}

/// What the `.words` files and the `list-words/` builds beside the loaded replacements hold, whether
/// or not this process takes them ([`list_words_enabled`]): the launcher asks for the key of a
/// settings file without having its switches itself, and [`digest_for_hw_rt_with_guard`] is that of
/// the ordinary builds in both.
pub fn list_words_files_digest() -> [u8; 32] {
    let _ = open();
    let mut h = blake3::Hasher::new();
    let mut entries: Vec<_> = files().iter().collect();
    entries.sort_unstable_by(|a, b| a.0.cmp(b.0));
    for (_, file) in entries {
        let (Some(dir), Some(name)) = (file.path.parent(), file.path.file_name()) else {
            continue;
        };
        for at in [
            dir.join(name).with_extension("words"),
            dir.join(LIST_WORDS_SUBDIR).join(name),
            dir.join("heap-2097152").join(LIST_WORDS_SUBDIR).join(name),
        ] {
            let bytes = std::fs::read(&at).unwrap_or_default();
            h.update(&(bytes.len() as u64).to_le_bytes());
            h.update(&bytes);
        }
    }
    *h.finalize().as_bytes()
}

/// Deterministic 32-byte digest of all active replacement shaders for a given
/// `hw_rt` mode (bytecode, `.views` / `.interface` metadata, and driver skips).
/// Ensures [`open`] has run so callers querying a settings-file `hw_rt` value
/// (e.g. `shader-key --settings`) never hash an uninitialized empty table.
pub fn digest_for_hw_rt(hw_rt: bool) -> [u8; 32] {
    digest_for_hw_rt_with_guard(hw_rt, committed_guard())
}

/// Deterministic 32-byte digest of all active replacement shaders (paths,
/// bytecode, `.views` / `.interface` metadata, and `hw_rt()` state). Used by
/// the pipeline warm-skip manifest and `shader-key` so any change in
/// `shader-replace/` invalidates cached pipeline-key -> blob-name mappings and
/// preloaded keys automatically on the first launch.
pub fn digest() -> [u8; 32] {
    static DIGEST: OnceLock<[u8; 32]> = OnceLock::new();
    *DIGEST.get_or_init(|| {
        let _ = open();
        crate::descriptor::host::probe_view_limit();
        hash_files(files(), xiaohu_shader::emit::hw_rt())
    })
}

/// Startup summary of loaded replacement shaders (no paths).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Summary {
    pub switched_off: bool,
    pub folder_found: bool,
    pub total: usize,
    pub rt_total: usize,
    pub rt_active: usize,
    pub non_rt: usize,
    pub refused: u64,
}

/// Summary of the shader-replacement table loaded at startup (no folder paths).
pub fn summary() -> Summary {
    if switched_off() {
        return Summary { switched_off: true, ..Default::default() };
    }
    let hw_rt = xiaohu_shader::emit::hw_rt();
    match FOLDER.get() {
        Some(Ok(map)) => {
            let rt_total = map.values().filter(|f| f.is_rt()).count();
            let total = map.len();
            let non_rt = total.saturating_sub(rt_total);
            let rt_active = if hw_rt { rt_total } else { 0 };
            Summary {
                switched_off: false,
                folder_found: total > 0,
                total,
                rt_total,
                rt_active,
                non_rt,
                refused: REFUSED.load(Relaxed),
            }
        }
        _ => Summary {
            switched_off: false,
            folder_found: false,
            refused: REFUSED.load(Relaxed),
            ..Default::default()
        },
    }
}

/// Programs replaced, files refused and files for programs that do not
/// translate (and have no interface of their own), since the start.
pub fn counts() -> [u64; 3] {
    [REPLACED.load(Relaxed), REFUSED.load(Relaxed), UNTRANSLATED.load(Relaxed)]
}

/// The diagnostics report's line.
#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    let [replaced, refused, untranslated] = counts();
    let without_translation = WITHOUT.load(Relaxed);
    tracing::debug!(
        replaced,
        without_translation,
        refused,
        untranslated,
        "shader replacements since the start: programs replaced, of which without a translation (an interface \
         from the layout), files refused (when the folder was read or at the program's first use), files for \
         programs that do not translate"
    );
}

#[cfg(test)]
mod tests {
    #[test]
    fn list_words_are_read_and_stand_beside_the_translations_user_data() {
        use super::{RootType, USER_TABLE_WORD, USER_ZERO, UserData, Words};
        let text = "# made\nrows 5\nzero 17\ntable 8 0\ntable 9 1\nword 0 0 86 # first\nword 1 1 3\n";
        let words = Words::parse(text).unwrap();
        assert_eq!((words.rows, words.zero), (5, Some(17)));
        assert_eq!(words.words, [(0, 0, 86), (1, 1, 3)]);
        let user = |index, slot, root, dword| UserData { index, slot, root, dword };
        let console = vec![
            user(8, 0, RootType::Table, 0),
            user(9, 1, RootType::Table, 0),
            user(10, 2, RootType::Table, 0),
            user(14, 4, RootType::Constants, 1),
            user(17, 0, RootType::Other(USER_ZERO), 0),
        ];
        let mut with = console.clone();
        words.add_to("pixel", &mut with).unwrap();
        assert_eq!(with.len(), console.len() + 2);
        assert!(with.windows(2).all(|u| u[0].index < u[1].index));
        assert!(with.iter().any(|u| (u.index, u.slot, u.root, u.dword) == (0, 0, RootType::Other(USER_TABLE_WORD), 86)));
        assert_eq!(with.iter().map(|u| u.index).max(), console.iter().map(|u| u.index).max(), "no more root constants");

        // Not where the translation keeps something else, without its zero, or with a table elsewhere.
        let refused = |change: &dyn Fn(&mut Vec<UserData>)| {
            let mut other = console.clone();
            change(&mut other);
            let before = other.len();
            assert!(words.add_to("pixel", &mut other).is_err());
            assert_eq!(other.len(), before, "a refusal leaves the interface as it was");
        };
        refused(&|u| u.push(user(1, 4, RootType::Constants, 0)));
        refused(&|u| u.retain(|u| u.root != RootType::Other(USER_ZERO)));
        refused(&|u| u[0].slot = 3);
        refused(&|u| u.push(user(20, 4, RootType::Constants, 0)));

        for bad in [
            "",
            "rows 5",
            "rows 5\ntable 8 0\nword 8 0 1",
            "rows 2\ntable 8 0\nword 0 0 1",
            "rows 5\ntable 8 0\nword 0 1 1",
            "rows 9\ntable 8 0\nword 0 0 1",
            "rows 5\ntable 8 0\nword 0 0",
            "rows 5\ntable 8 0\nwords 0 0 1",
        ] {
            assert!(Words::parse(bad).is_err(), "{bad:?}");
        }
        // A graphics program must add the zero; a compute program has none.
        let bare = Words::parse("rows 2\ntable 4 0\nword 0 0 1").unwrap();
        let mut compute = vec![user(4, 0, RootType::Table, 0)];
        assert!(bare.add_to("mesh", &mut compute).is_err());
        bare.add_to("compute", &mut compute).unwrap();
        assert_eq!(compute.len(), 2);
    }

    #[test]
    fn list_words_switch() {
        use super::{ListWords, list_words_of};
        let of = |v| {
            let ListWords { replaced, translated } = list_words_of(v);
            (replaced, translated)
        };
        assert_eq!(of(None), (false, false));
        assert_eq!(of(Some("0")), (false, false));
        assert_eq!(of(Some("on")), (true, true));
        assert_eq!(of(Some(" Replaced ")), (true, false));
        assert_eq!(of(Some("translated")), (false, true));
    }

    /// Every `.words` file parses, belongs to a source that declares its lists through the header,
    /// and gives a graphics program no more root constants than the source has.
    #[test]
    fn list_words_files_match_the_sources() {
        use super::Words;
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace");
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            let name = path.file_name().unwrap().to_str().unwrap().to_owned();
            if !name.ends_with(".words") {
                continue;
            }
            let words = Words::parse(&std::fs::read_to_string(&path).unwrap()).unwrap_or_else(|e| panic!("{name}: {e}"));
            let mut source = std::fs::read_to_string(path.with_extension("hlsl")).unwrap();
            for header in std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()) {
                let header_name = header.file_name().unwrap().to_str().unwrap().to_owned();
                if header_name.ends_with(".hlsli")
                    && header_name != "list_words.hlsli"
                    && source.contains(&format!("#include \"{header_name}\""))
                {
                    source += &std::fs::read_to_string(&header).unwrap();
                }
            }
            assert!(source.contains("XIAOHU_TABLE_LISTS("), "{name}: its source reads the lists itself");
            let rows = source.split("XIAOHU_USER_DATA(ud, ").nth(1).and_then(|s| s.split(')').next()).unwrap();
            let rows: u32 = rows.parse().unwrap();
            assert!(words.rows >= rows, "{name}");
            if !name.ends_with(".compute.words") {
                assert_eq!(words.rows, rows, "{name}: the stages of a draw share 64 root dwords");
                assert!(words.zero.is_some(), "{name}: no host's zero");
            }
        }
    }

    use super::*;

    #[test]
    fn corrupt_bundled_shader_is_rejected_without_rewriting_its_digest() {
        let mut bytes = [0u8; 32];
        let digest = xiaohu_shader::emit::container_digest(&bytes);
        bytes[4..20].copy_from_slice(&digest);
        assert_eq!(super::check_digest(&mut bytes, true), Ok(false));
        bytes[31] ^= 1;
        assert!(super::check_digest(&mut bytes, true).is_err());
        assert_eq!(&bytes[4..20], &digest);
        assert_eq!(super::check_digest(&mut bytes, false), Ok(true));
        assert_eq!(super::check_digest(&mut bytes, true), Ok(false));
    }

    #[test]
    fn psv_requires_the_entire_declared_record_including_flags() {
        let mut bytes = [0u8; 36];
        bytes[4..8].copy_from_slice(&1u32.to_le_bytes());
        bytes[8..12].copy_from_slice(&24u32.to_le_bytes());
        assert_eq!(super::psv_bindings(&bytes).unwrap().len(), 1);
        assert!(super::psv_bindings(&bytes[..35]).is_err());
        bytes[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(super::psv_bindings(&bytes).is_err());
    }

    #[test]
    fn replacement_folder_is_looked_for_beside_the_exe_then_in_both_build_tree_layouts() {
        use std::path::Path;
        let repo = Path::new("repo");
        let target = repo.join("target");
        // `cargo build --release -p xiaohu`: target\release\victory.exe, and build.rs
        // writes target\shader-replace, one level up.
        let plain = target.join("release");
        assert_eq!(
            super::candidates(&plain),
            vec![
                plain.join("shader-replace"),
                target.join("shader-replace"),
                repo.join("shader-replace"),
            ]
        );
        // `--target x86_64-pc-windows-msvc`: target\<target>\release\victory.exe,
        // two levels up, as before, and not target\<target>\shader-replace,
        // which the build never writes.
        let explicit = target.join("x86_64-pc-windows-msvc").join("release");
        assert_eq!(super::candidates(&explicit), vec![explicit.join("shader-replace"), target.join("shader-replace")]);
    }

    #[test]
    fn a_stale_target_triple_shader_replace_does_not_win_over_the_build_output() {
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let repo = std::env::temp_dir().join(format!("xiaohu-shader-replace-order-{}-{unique}", std::process::id()));
        let triple = repo.join("target").join("x86_64-pc-windows-msvc");
        let built = repo.join("target").join("shader-replace");
        std::fs::create_dir_all(triple.join("shader-replace")).unwrap();
        std::fs::create_dir_all(triple.join("release")).unwrap();
        std::fs::create_dir_all(&built).unwrap();
        let found = super::first_folder(&super::candidates(&triple.join("release")));
        std::fs::remove_dir_all(&repo).unwrap();
        assert_eq!(found, Some(built));
    }

    #[test]
    fn empty_or_non_dxil_folder_beside_exe_does_not_win_over_populated_set() {
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let repo = std::env::temp_dir().join(format!("xiaohu-shader-replace-empty-{}-{unique}", std::process::id()));
        let release = repo.join("target").join("release");
        let beside = release.join("shader-replace");
        let built = repo.join("target").join("shader-replace");
        std::fs::create_dir_all(&beside).unwrap();
        std::fs::create_dir_all(&built).unwrap();
        // A subdirectory ending in .dxil and non-.dxil files do not count as compiled replacements.
        std::fs::create_dir_all(beside.join("not-a-file.dxil")).unwrap();
        std::fs::write(beside.join("002e93a6cc2aa355.compute.hlsl"), b"// source").unwrap();
        std::fs::write(built.join("002e93a6cc2aa355.compute.dxil"), b"DXBC").unwrap();
        std::fs::write(built.join("02737aba304c298a.compute.DXIL"), b"DXBC").unwrap();

        let looked = super::candidates(&release);
        assert_eq!(super::count_dxil(&beside), 0);
        assert_eq!(super::count_dxil(&built), 2);
        assert_eq!(super::first_folder(&looked), Some(built.clone()));

        // Once the folder beside the exe holds a .dxil file, it takes precedence again.
        std::fs::write(beside.join("002e93a6cc2aa355.compute.dxil"), b"DXBC").unwrap();
        assert_eq!(super::count_dxil(&beside), 1);
        assert_eq!(super::first_folder(&looked), Some(beside.clone()));

        // If every candidate is empty, the first existing folder is still returned so `read` warns.
        std::fs::remove_file(beside.join("002e93a6cc2aa355.compute.dxil")).unwrap();
        std::fs::remove_file(built.join("002e93a6cc2aa355.compute.dxil")).unwrap();
        std::fs::remove_file(built.join("02737aba304c298a.compute.DXIL")).unwrap();
        assert_eq!(super::first_folder(&looked), Some(beside));

        std::fs::remove_dir_all(&repo).unwrap();
    }

    #[test]
    fn the_sets_that_lose_or_are_never_searched_are_named_and_the_taken_one_is_not() {
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("xiaohu-shader-replace-others-{}-{unique}", std::process::id()));
        let repo = root.join("repo");
        let package_bin = root.join("Xiaohu").join("bin");
        let packaged = package_bin.join("shader-replace");
        let sibling = root.join("Xiaohu").join("shader-replace");
        let built = repo.join("target").join("shader-replace");
        std::fs::create_dir_all(&packaged).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        std::fs::create_dir_all(&built).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[workspace]\n").unwrap();
        let looked = vec![packaged.clone(), sibling.clone()];
        // Started from the checkout: its build output is named although the
        // search path never reached it, and the candidates after `taken` too.
        let from_checkout = super::other_sets(&packaged, &looked, Some(&repo));
        // Started from a package: nothing of the checkout is named.
        let from_package = super::other_sets(&packaged, &looked, Some(&package_bin));
        // A build output that is already a candidate is not named twice.
        let candidate_copy = super::other_sets(&packaged, &looked, Some(&repo));
        let deduplicated = super::other_sets(&built, &[packaged.clone(), built.clone()], Some(&repo));
        // Every set is the taken one: nothing to say.
        let alone = super::other_sets(&packaged, std::slice::from_ref(&packaged), None);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(from_checkout, vec![sibling.clone(), built.clone()]);
        assert_eq!(from_package, vec![sibling.clone()]);
        assert_eq!(candidate_copy, from_checkout);
        assert_eq!(deduplicated, vec![packaged]);
        assert!(alone.is_empty());
    }

    #[test]
    fn no_set_that_exists_is_reported_as_none() {
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("xiaohu-shader-replace-none-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let looked = vec![root.join("bin").join("shader-replace"), root.join("target").join("shader-replace")];
        let taken = super::first_folder(&looked);
        let others = super::other_sets(&root, &looked, Some(&root));
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(taken, None);
        assert!(others.is_empty());
    }

    #[test]
    fn replacement_hash_uses_inline_u64_and_preserves_filename_format() {
        assert_eq!(
            std::mem::size_of::<super::ReplacementHash>(),
            std::mem::size_of::<u64>()
        );
        let hash = super::ReplacementHash::parse("191ecaed66eea3b1").unwrap();
        assert_eq!(hash.0, 0x191ecaed66eea3b1);

        assert!(super::ReplacementHash::parse("191ECAED66EEA3B1").is_none());
        assert!(super::ReplacementHash::parse("191ecaed66eea3").is_none());
        assert!(super::ReplacementHash::parse("191ecaed66eea3bZ").is_none());
        let (parsed, stage, _) = super::key("191ecaed66eea3b1.compute.dxil", ".dxil").unwrap();
        assert_eq!(super::ReplacementHash::parse(&parsed), Some(hash));
        assert_eq!(stage, "compute");
        assert!(super::key("191ECAED66EEA3B1.compute.dxil", ".dxil").is_none());
    }

    #[test]
    fn with_views_replaces_generic_rtas_ordering_without_conflict() {
        let host = HostShader {
            stage: HwStage::Cs,
            dxil: Vec::new(),
            user_data: vec![
                UserData { index: 0, slot: 0, root: RootType::Table, dword: 0 },
                UserData { index: 1, slot: 1, root: RootType::Other(USER_RTAS), dword: 8 },
                UserData { index: 2, slot: 1, root: RootType::Other(USER_RTAS + 1), dword: 24 },
                UserData { index: 3, slot: 0, root: RootType::Other(USER_RTAS_HEAP), dword: 0 },
            ],
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: vec![SLOT_TABLES, SLOT_RTAS, SLOT_RTAS + 1],
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
            packed_shifts: false,
            promoted_cbvs: Vec::new(),
            promoted_srvs: Vec::new(),
        };
        let declared = [
            View { k: 0, slot: 1, dword: 24, positions: true },
            View { k: 1, slot: 1, dword: 8, positions: false },
        ];
        let out = with_views(&host, &declared).expect("views should install cleanly");
        assert!(out.root_srvs.contains(&SLOT_RTAS));
        assert!(out.root_srvs.contains(&(SLOT_RTAS + 1)));
        assert!(out.root_uavs.contains(&crate::rt::SLOT_INSTANCES));
        assert!(out.root_uavs.contains(&crate::rt::SLOT_POOL));
        assert!(out.root_uavs.contains(&SLOT_RT_COUNTS));
        assert!(
            !out.user_data.iter().any(|u| u.root == RootType::Other(USER_RTAS_HEAP)),
            "USER_RTAS_HEAP should be stripped when replacement declares its own .views"
        );
        let k0 = out
            .user_data
            .iter()
            .find(|u| u.root == RootType::Other(USER_RTAS))
            .expect("k=0 user data");
        assert_eq!((k0.slot, k0.dword), (1, 24));
    }

    fn maker(vendor_id: Option<u32>) -> MakerHost {
        MakerHost { vendor_id, ..Default::default() }
    }

    const NOT_NVIDIA: [Option<u32>; 3] = [Some(0x1002), Some(0x8086), None];

    #[test]
    fn a_replacement_that_reads_the_hosts_zero_needs_one_declared() {
        // The final composite: tables at dwords 8 and 9, the zero at 10.
        let tables = [
            UserData { index: 8, slot: 0, root: RootType::Table, dword: 0 },
            UserData { index: 9, slot: 1, root: RootType::Table, dword: 0 },
        ];
        let zero = UserData { index: 10, slot: 0, root: RootType::Other(USER_ZERO), dword: 0 };
        let with_zero = [tables[0], tables[1], zero];
        let composite = "6318f669e4f17d65";
        assert!(!misses_host_zero(composite, "pixel", MakerBuild::Ordinary, &with_zero));
        assert!(misses_host_zero(composite, "pixel", MakerBuild::Ordinary, &tables));
        assert!(misses_host_zero("fd08d25a8c755b78", "mesh", MakerBuild::Ordinary, &tables));
        // The portable build reads none, nor do compute programs and the replacements for every card.
        assert!(!misses_host_zero(composite, "pixel", MakerBuild::Portable, &tables));
        assert!(!misses_host_zero("5a51983c7d66607b", "compute", MakerBuild::Ordinary, &tables));
        assert!(!misses_host_zero("7c649c422f6208e4", "pixel", MakerBuild::Ordinary, &tables));
    }

    /// Only the listed programs, only where asked for; each has a build that needs the committed
    /// guard, so it is a ray tracing one and never one of those proven on NVIDIA only.
    #[test]
    fn ray_bin_counters_are_left_out_only_where_asked() {
        assert!(RAY_BIN_COUNTERS.is_sorted(), "searched by halves");
        for hash in RAY_BIN_COUNTERS {
            assert!(left_out_for_ray_bins(hash, true), "{hash}");
            assert!(!left_out_for_ray_bins(hash, false), "{hash}");
            assert!(needs_committed_guard(hash) && !NVIDIA_ONLY.contains(&hash), "{hash}");
        }
        for hash in ["191ecaed66eea3b1", "4e816e1ef600ddcf", "002e93a6cc2aa355", "1aa247ed3653b616"] {
            assert!(!left_out_for_ray_bins(hash, true), "{hash}");
        }
    }

    /// One program, on AMD cards alone; every other maker's card keeps what it had.
    #[test]
    fn half_tile_sums_are_left_out_on_amd_alone() {
        assert!(!whole_tiles_for(None, || Some(0x1002)), "no such card has run with it yet");
        assert!(whole_tiles_for(Some(" Auto "), || Some(0x1002)));
        for vendor in [Some(NVIDIA_VENDOR_ID), Some(0x8086), None] {
            assert!(!whole_tiles_for(None, || vendor), "{vendor:?}");
            assert!(!whole_tiles_for(Some("auto"), || vendor), "{vendor:?}");
            assert!(whole_tiles_for(Some("on"), || vendor), "{vendor:?} asked");
        }
        assert!(!whole_tiles_for(Some("0"), || Some(0x1002)));

        assert_eq!(HALF_TILES, ["4e816e1ef600ddcf"]);
        for hash in HALF_TILES {
            assert!(left_out_for_half_tiles(hash, true) && !left_out_for_half_tiles(hash, false));
            assert!(needs_committed_guard(hash) && !NVIDIA_ONLY.contains(&hash));
            assert!(!left_out_for_ray_bins(hash, true), "Intel's rule does not name it");
        }
        // Its translation has no ray query: left out, every ray of it would miss.
        assert!(!left_out_for_half_tiles("b0f711280e298008", true));
        for sound in ["2561af9577c47289", "b8f3f7979d6bbc50", "0f9382de73901605", "caf96a3229145fa6"] {
            assert!(!left_out_for_half_tiles(sound, true), "{sound}");
        }
    }

    #[test]
    fn the_rigid_plants_that_lose_triangles_run_as_translated() {
        for hash in LOSES_TRIANGLES {
            assert!(NVIDIA_ONLY.contains(&hash), "{hash} is a replacement of ours");
        }
        // The plants that bend have a list entry of their own and lose none.
        assert!(!LOSES_TRIANGLES.contains(&"89a622617919c92a") && !LOSES_TRIANGLES.contains(&"fe660f2d6d57de76"));
    }

    #[test]
    fn nvidia_only_replacements_are_left_out_off_nvidia() {
        let none = MakerSet::default();
        for hash in NVIDIA_ONLY {
            for vendor in NOT_NVIDIA {
                assert_eq!(maker_build(hash, maker(vendor), &none), MakerBuild::LeftOut, "{hash} on {vendor:?}");
                let any = MakerHost { any_card: true, ..maker(vendor) };
                assert_ne!(maker_build(hash, any, &none), MakerBuild::LeftOut, "{hash} forced on any card");
            }
            assert_eq!(maker_build(hash, maker(Some(NVIDIA_VENDOR_ID)), &none), MakerBuild::Ordinary, "{hash} on NVIDIA");
        }
        assert_eq!(
            maker_build("191ecaed66eea3b1", maker(Some(0x1002)), &none),
            MakerBuild::Ordinary,
            "older replacements stay on every card"
        );
    }

    #[test]
    fn amd_set_safe_loads_exactly_the_safe_ones_and_never_an_unfit_build() {
        let keep_off = ["a53a7977fe762268", "be6ce5d849d51127", "55679a0547649d0b", "71883e40620a567a"];
        let safe = parse_amd_set(Some("safe")).unwrap();
        assert_eq!(safe.chosen.len(), 39);
        for vendor in NOT_NVIDIA {
            let mut loaded: Vec<&str> = Vec::new();
            for hash in NVIDIA_ONLY {
                if maker_build(hash, maker(vendor), &safe) != MakerBuild::LeftOut {
                    loaded.push(hash);
                }
            }
            assert_eq!(loaded.len(), 39, "{vendor:?}");
            for hash in keep_off {
                assert!(NVIDIA_ONLY.contains(&hash) && !loaded.contains(&hash), "{hash}");
            }
            // One that needs a portable build is never given its ordinary one, forced or not.
            for (hash, portable) in AMD_SAFE {
                let build = if portable { MakerBuild::Portable } else { MakerBuild::Ordinary };
                assert_eq!(maker_build(hash, maker(vendor), &safe), build, "{hash}");
                let any = MakerHost { any_card: true, ..maker(vendor) };
                assert_eq!(maker_build(hash, any, &MakerSet::default()), build, "{hash} forced");
            }
        }
        // An NVIDIA card keeps what it has, unless it is asked to show the portable builds.
        let nvidia = maker(Some(NVIDIA_VENDOR_ID));
        let here = parse_amd_set(Some("safe,here")).unwrap();
        for hash in NVIDIA_ONLY {
            assert_eq!(maker_build(hash, nvidia, &safe), MakerBuild::Ordinary, "{hash}");
            let build =
                if portable_hashes().contains(&hash) { MakerBuild::Portable } else { MakerBuild::Ordinary };
            assert_eq!(maker_build(hash, nvidia, &here), build, "{hash} here");
        }
        // Cards whose translations keep the lane loops or lack barycentrics.
        let old = MakerHost { keeps_waterfall: true, no_barycentrics: true, ..maker(Some(0x1002)) };
        assert_eq!(maker_build("19acd330dacc8f32", old, &safe), MakerBuild::LeftOut);
        assert_eq!(maker_build("64ea0f3428db6a24", old, &safe), MakerBuild::Portable);
        let arc = MakerHost { no_barycentrics: true, ..maker(Some(0x8086)) };
        assert_eq!(maker_build(READS_BARYCENTRICS, arc, &safe), MakerBuild::LeftOut);
        assert_eq!(maker_build("19acd330dacc8f32", arc, &safe), MakerBuild::Portable);
    }

    #[test]
    fn amd_set_is_off_by_default_and_halves_down_to_one_program() {
        for off in [None, Some(""), Some("0"), Some("off"), Some("safe,off")] {
            assert_eq!(parse_amd_set(off), Ok(MakerSet::default()), "{off:?}");
        }
        let chosen = |v: &str| parse_amd_set(Some(v)).unwrap().chosen;
        let all = chosen("safe");
        for n in [2usize, 4, 8, 16, 32, 39] {
            let parts: Vec<&str> = (1..=n).flat_map(|k| chosen(&format!("safe,{k}/{n}"))).collect();
            assert_eq!(parts, all, "the {n} parts are the set, each program once");
        }
        // Each half is made of the two quarters inside it.
        for k in 1..=2 {
            let mut quarters = chosen(&format!("{}/4", 2 * k - 1));
            quarters.extend(chosen(&format!("{}/4", 2 * k)));
            assert_eq!(chosen(&format!("{k}/2")), quarters);
        }
        assert!((1..=39).all(|k| chosen(&format!("{k}/39")).len() == 1));
        // Two parts in one value are both taken, not the last alone.
        assert_eq!(chosen("safe,1/2,2/2"), all);
        assert_eq!(chosen("safe,1/4,2/4"), chosen("1/2"));
        assert_eq!(chosen("19acd330"), ["19acd330dacc8f32"]);
        assert_eq!(chosen("safe,-19acd330dacc8f32").len(), 38);
        assert_eq!(chosen("-19acd330").len(), 38);
        for wrong in ["save", "3/2", "0/2", "1/0", "19acd33", "a53a7977", "safe,-ffffffff"] {
            assert!(parse_amd_set(Some(wrong)).is_err(), "{wrong}");
        }
    }

    #[test]
    fn amd_set_lists_are_whole() {
        let mut hashes: Vec<&str> = AMD_SAFE.iter().map(|s| s.0).collect();
        assert!(hashes.iter().all(|hash| NVIDIA_ONLY.contains(hash)));
        hashes.sort_unstable();
        hashes.dedup();
        assert_eq!(hashes.len(), 39, "no program twice");
        assert_eq!(portable_hashes().len(), 31);
        for hash in PER_LANE_HEAP_PIXELS {
            assert!(portable_hashes().contains(&hash), "{hash}");
        }
    }

    #[test]
    fn nvidia_umd_version_parsing_and_oom_range() {
        let pack = |a: u64, b: u64, c: u64, d: u64| (a << 48) | (b << 32) | (c << 16) | d;

        // 32.0.16.1742 -> 617.42 (affected)
        let v61742 = parse_nvidia_umd_version(pack(32, 0, 16, 1742)).expect("617.42");
        assert_eq!(v61742, 61_742);
        assert!(is_nvidia_616_oom_driver(v61742));

        // The boundary: 616.00 and everything newer
        let v61599 = parse_nvidia_umd_version(pack(32, 0, 16, 1599)).expect("615.99");
        assert_eq!(v61599, 61_599);
        assert!(!is_nvidia_616_oom_driver(v61599));

        let v61600 = parse_nvidia_umd_version(pack(32, 0, 16, 1600)).expect("616.00");
        assert_eq!(v61600, 61_600);
        assert!(is_nvidia_616_oom_driver(v61600));

        let v62099 = parse_nvidia_umd_version(pack(32, 0, 16, 2099)).expect("620.99");
        assert_eq!(v62099, 62_099);
        assert!(is_nvidia_616_oom_driver(v62099));

        let v62100 = parse_nvidia_umd_version(pack(32, 0, 16, 2100)).expect("621.00");
        assert_eq!(v62100, 62_100);
        assert!(is_nvidia_616_oom_driver(v62100));

        // Older branches are unaffected; newer ones are in
        let v56636 = parse_nvidia_umd_version(pack(32, 0, 15, 6636)).expect("566.36");
        assert_eq!(v56636, 56_636);
        assert!(!is_nvidia_616_oom_driver(v56636));

        let v70100 = parse_nvidia_umd_version(pack(33, 0, 17, 100)).expect("701.00");
        assert_eq!(v70100, 70_100);
        assert!(is_nvidia_616_oom_driver(v70100));

        // Malformed / non-NVIDIA encodings rejected cleanly
        assert_eq!(parse_nvidia_umd_version(0), None);
        assert_eq!(parse_nvidia_umd_version(pack(32, 0, 9, 1742)), None);
        assert_eq!(parse_nvidia_umd_version(pack(32, 0, 16, 10_000)), None);
    }

    #[test]
    fn compiled_replacement_folder_loads_with_zero_refusals() {
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("xiaohu-shader-fixture-{}-{unique}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _fixture = Fixture(dir.clone());
        let sources = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace");
        let dxc = std::env::var_os("DXC").map(PathBuf::from).or_else(|| {
            let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
            std::fs::read_dir(kits).ok()?.filter_map(Result::ok)
                .map(|entry| entry.path().join("x64/dxc.exe")).filter(|exe| exe.is_file()).max()
        }).unwrap_or_else(|| PathBuf::from("dxc"));
        for entry in std::fs::read_dir(sources).unwrap() {
            let path = entry.unwrap().path();
            match path.extension().and_then(|ext| ext.to_str()) {
                Some("views" | "interface") => {
                    std::fs::copy(&path, dir.join(path.file_name().unwrap())).unwrap();
                }
                Some("hlsl") => {
                    let stem = Path::new(path.file_stem().unwrap());
                    let profile = match stem.extension().and_then(|stage| stage.to_str()) {
                        Some("compute") => "cs_6_6",
                        Some("pixel") => "ps_6_6",
                        Some("vertex") => "vs_6_6",
                        Some("mesh") => "ms_6_6",
                        stage => panic!("unexpected stage {stage:?} in {}", path.display()),
                    };
                    let mut cmd = std::process::Command::new(&dxc);
                    cmd.args(["-T", profile, "-E", "main", "-HV", "2021", "-O3", "-Qstrip_reflect",
                              "-Qstrip_debug", "-DXIAOHU_VIEW_HEAP_SIZE=1000000u"]);
                    if std::fs::read_to_string(&path)
                        .is_ok_and(|s| s.lines().any(|l| l.trim() == "// xiaohu-dxc: -Gis"))
                    {
                        cmd.arg("-Gis");
                    }
                    let output = cmd
                        .arg(&path).arg("-Fo").arg(dir.join(path.file_name().unwrap()).with_extension("dxil"))
                        .output().expect("start dxc for shader fixture");
                    assert!(output.status.success(), "{}: {}", path.display(), String::from_utf8_lossy(&output.stderr));
                }
                _ => {}
            }
        }
        let before_refused = REFUSED.load(Relaxed);
        let loaded = read(&dir).expect("shader-replace folder should read cleanly");
        let added_refused = REFUSED.load(Relaxed) - before_refused;
        assert_eq!(added_refused, 0, "expected 0 refused replacement shader files");
        assert_eq!(loaded.len(), 130, "expected all 130 compiled replacement shaders");
        assert_eq!(loaded.values().filter(|f| !f.views.is_empty()).count(), 64);
        assert_eq!(loaded.values().filter(|f| f.interface.is_some()).count(), 6);
        for ((hash, stage), f) in &loaded {
            for b in &f.bindings {
                if b.structure {
                    assert!(
                        u8::try_from(b.lower).is_ok_and(is_rtas_slot),
                        "{hash}.{stage} binds RTAS at unexpected register {b}"
                    );
                }
            }
        }
    }

    #[test]
    fn digest_hashes_interface_fields_and_hw_rt() {
        let make_file = |iface: Option<Interface>| File {
            path: PathBuf::from("0123456789abcdef.compute.dxil"),
            bytes: vec![1, 2, 3, 4],
            digest_set: false,
            bindings: Vec::new(),
            views: Vec::new(),
            heap: false,
            interface: iface,
            od: None,
            small: None,
            structured: None,
            rt_counters: None,
        local_shadow_avg: None,
        road_sample_grad: None,
        loop_bounds: None,
        list_words: None,
        words: None,
        short_wind: None,
        short_chain: None,
        group_vote: None,
        vote: false,
        pair_halves: None,
            wide: None,
            intel: None,
        };
        let digest_with = |iface: Option<Interface>, hw_rt: bool| {
            let mut m = HashMap::new();
            m.insert((ReplacementHash::parse("0123456789abcdef").unwrap(), "compute"), make_file(iface));
            hash_files(&m, hw_rt)
        };

        let d_none = digest_with(None, false);
        let d_empty = digest_with(Some(Interface::default()), false);
        let d_gb = digest_with(
            Some(Interface { group_base: Some(7), strides: false, samplers: Vec::new() }),
            false,
        );
        let d_gb2 = digest_with(
            Some(Interface { group_base: Some(8), strides: false, samplers: Vec::new() }),
            false,
        );
        let d_strides = digest_with(
            Some(Interface { group_base: Some(7), strides: true, samplers: Vec::new() }),
            false,
        );
        let d_samp_a = digest_with(
            Some(Interface {
                group_base: Some(7),
                strides: true,
                samplers: vec![([1, 2, 3, 4], false)],
            }),
            false,
        );
        let d_samp_b = digest_with(
            Some(Interface {
                group_base: Some(7),
                strides: true,
                samplers: vec![([1, 2, 3, 4], true)],
            }),
            false,
        );
        let d_samp_c = digest_with(
            Some(Interface {
                group_base: Some(7),
                strides: true,
                samplers: vec![([1, 2, 3, 5], true)],
            }),
            false,
        );
        let d_rt = digest_with(Some(Interface::default()), true);

        let all = [d_none, d_empty, d_gb, d_gb2, d_strides, d_samp_a, d_samp_b, d_samp_c, d_rt];
        for i in 0..all.len() {
            for j in (i + 1)..all.len() {
                assert_ne!(all[i], all[j], "digest pair ({i}, {j}) should differ");
            }
        }
    }

    #[test]
    fn nvidia_blackwell_detection_distinguishes_rtx50_from_earlier_gens() {
        for (dev, name) in [
            (0x2B85, "NVIDIA GeForce RTX 5090"),
            (0x2C02, "NVIDIA GeForce RTX 5080"),
            (0x2C05, "NVIDIA GeForce RTX 5070 Ti"),
            (0x2F04, "NVIDIA GeForce RTX 5070"),
            (0x2D19, "NVIDIA GeForce RTX 5060 Laptop GPU"),
            (0x2BB1, "NVIDIA RTX PRO 6000 Blackwell Workstation Edition"),
        ] {
            assert!(is_nvidia_blackwell_description(name), "{name}");
            assert!(is_nvidia_blackwell_device_id(NVIDIA_VENDOR_ID, dev), "0x{dev:04x}");
            assert!(is_nvidia_blackwell(NVIDIA_VENDOR_ID, dev, Some(name)), "{name}");
            assert!(is_nvidia_blackwell(NVIDIA_VENDOR_ID, dev, None), "id only 0x{dev:04x}");
        }
        for (dev, name) in [
            (0x2786, "NVIDIA GeForce RTX 4070"),
            (0x2684, "NVIDIA GeForce RTX 4090"),
            (0x2705, "NVIDIA GeForce RTX 4070 Ti SUPER"),
            (0x2206, "NVIDIA GeForce RTX 3080"),
            (0x1E82, "NVIDIA GeForce RTX 2080"),
            (0x1EB0, "Quadro RTX 5000"),
            (0x26B2, "NVIDIA RTX 5000 Ada Generation"),
        ] {
            assert!(!is_nvidia_blackwell_description(name), "{name}");
            assert!(!is_nvidia_blackwell_device_id(NVIDIA_VENDOR_ID, dev), "0x{dev:04x}");
            assert!(!is_nvidia_blackwell(NVIDIA_VENDOR_ID, dev, Some(name)), "{name}");
        }
        // Non-NVIDIA vendor is never Blackwell even with matching device ID
        assert!(!is_nvidia_blackwell(0x1002, 0x2B85, Some("AMD Radeon RX 9070 XT")));
        assert!(!is_nvidia_blackwell(0x8086, 0x2B85, Some("Intel Arc B580")));
    }

    #[test]
    fn nvidia_shadow_replace_decision_table() {
        const NV: Option<u32> = Some(NVIDIA_VENDOR_ID);
        const RTX5090: Option<u32> = Some(0x2B85);
        const RTX4070: Option<u32> = Some(0x2786);
        const RTX3080: Option<u32> = Some(0x2206);
        const RTX2080: Option<u32> = Some(0x1E82);

        // auto: RTX 50 + 616.00 or newer -> None (generic), with or without sidecars; never Od or Small automatically
        for drv in [61_600, 61_664, 61_742, 62_099, 62_100, 62_140, 62_147, 70_100] {
            let d_od = decide_nvidia_shadow_replace(
                NV, RTX5090, Some("NVIDIA GeForce RTX 5090"), Some(drv), None, false, true, true,
            );
            assert_eq!(d_od.build, ShadowReplaceBuild::None);
            assert!(!d_od.missing_od_sidecar);
            assert!(!d_od.missing_small_sidecar);

            let d_miss = decide_nvidia_shadow_replace(
                NV, RTX5090, Some("NVIDIA GeForce RTX 5090"), Some(drv), Some("auto"), false, false, false,
            );
            assert_eq!(d_miss.build, ShadowReplaceBuild::None);
            assert!(!d_miss.missing_od_sidecar);
            assert!(!d_miss.missing_small_sidecar);
        }

        // auto: RTX 50 on a driver older than 616.00 (or driver unknown) -> O3
        for drv in [Some(61_599), Some(57_216), None] {
            let d = decide_nvidia_shadow_replace(
                NV, RTX5090, Some("NVIDIA GeForce RTX 5090"), drv, None, false, true, true,
            );
            assert_eq!(d.build, ShadowReplaceBuild::O3);
            assert!(!d.missing_od_sidecar);
            assert!(!d.missing_small_sidecar);
        }

        // auto: RTX 20/30/40 on 617.42 -> O3 (restored; the compiler fault only hits RTX 50)
        for (dev, name) in [
            (RTX4070, "NVIDIA GeForce RTX 4070"),
            (RTX3080, "NVIDIA GeForce RTX 3080"),
            (RTX2080, "NVIDIA GeForce RTX 2080"),
        ] {
            let d = decide_nvidia_shadow_replace(NV, dev, Some(name), Some(61_742), None, false, false, false);
            assert_eq!(d.build, ShadowReplaceBuild::O3);
            assert!(!d.missing_od_sidecar);
            assert!(!d.missing_small_sidecar);
        }

        // Non-NVIDIA -> O3
        let d_amd = decide_nvidia_shadow_replace(Some(0x1002), Some(0x7550), None, None, None, false, true, true);
        assert_eq!(d_amd.build, ShadowReplaceBuild::O3);

        // Explicit switch overrides: 1 / o3 / small / od / 0
        for sw in ["1", "o3", "O3", "on"] {
            let d = decide_nvidia_shadow_replace(
                NV, RTX5090, Some("NVIDIA GeForce RTX 5090"), Some(61_742), Some(sw), false, true, true,
            );
            assert_eq!(d.build, ShadowReplaceBuild::O3);
            assert!(!d.missing_od_sidecar);
            assert!(!d.missing_small_sidecar);
        }
        for sw in ["small", "SMALL"] {
            let d_small = decide_nvidia_shadow_replace(
                NV, RTX5090, Some("NVIDIA GeForce RTX 5090 Laptop GPU"), Some(62_147), Some(sw), false, false, true,
            );
            assert_eq!(d_small.build, ShadowReplaceBuild::Small);
            assert!(!d_small.missing_od_sidecar);
            assert!(!d_small.missing_small_sidecar);

            let d_small_miss = decide_nvidia_shadow_replace(
                NV, RTX5090, Some("NVIDIA GeForce RTX 5090 Laptop GPU"), Some(62_147), Some(sw), false, true, false,
            );
            assert_eq!(d_small_miss.build, ShadowReplaceBuild::None);
            assert!(!d_small_miss.missing_od_sidecar);
            assert!(d_small_miss.missing_small_sidecar);
        }
        let d_force_od = decide_nvidia_shadow_replace(
            NV, RTX4070, Some("NVIDIA GeForce RTX 4070"), Some(61_088), Some("od"), false, true, true,
        );
        assert_eq!(d_force_od.build, ShadowReplaceBuild::Od);
        assert!(!d_force_od.missing_od_sidecar);
        assert!(!d_force_od.missing_small_sidecar);

        let d_force_od_missing = decide_nvidia_shadow_replace(
            NV, RTX4070, Some("NVIDIA GeForce RTX 4070"), Some(61_088), Some("od"), false, false, true,
        );
        assert_eq!(d_force_od_missing.build, ShadowReplaceBuild::None);
        assert!(d_force_od_missing.missing_od_sidecar);
        assert!(!d_force_od_missing.missing_small_sidecar);

        for sw in ["0", "off", "skip"] {
            let d = decide_nvidia_shadow_replace(
                NV, RTX4070, Some("NVIDIA GeForce RTX 4070"), Some(61_088), Some(sw), true, true, true,
            );
            assert_eq!(d.build, ShadowReplaceBuild::None);
            assert!(!d.missing_od_sidecar);
            assert!(!d.missing_small_sidecar);
            assert_eq!(d.reason, "switch override (0)");

            // Explicit skip on Blackwell 616+ is still distinguished from auto / missing-sidecar.
            let d_bw = decide_nvidia_shadow_replace(
                NV, RTX5090, Some("NVIDIA GeForce RTX 5090"), Some(61_742), Some(sw), false, false, false,
            );
            assert_eq!(d_bw.build, ShadowReplaceBuild::None);
            assert!(!d_bw.missing_od_sidecar);
            assert!(!d_bw.missing_small_sidecar);
            assert_eq!(d_bw.reason, "switch override (0)");
        }

        // Legacy XIAOHU_FORCE_191ECAED=1 forces O3 when switch is unset/auto
        let d_legacy = decide_nvidia_shadow_replace(
            NV, RTX5090, Some("NVIDIA GeForce RTX 5090"), Some(61_742), None, true, true, true,
        );
        assert_eq!(d_legacy.build, ShadowReplaceBuild::O3);
    }

    #[test]
    fn digest_distinguishes_o3_small_od_and_skip_builds() {
        let od = File {
            path: PathBuf::from("nvidia-od/191ecaed66eea3b1.compute.dxil"),
            bytes: vec![9, 8, 7, 6, 5],
            digest_set: false,
            bindings: Vec::new(),
            views: Vec::new(),
            heap: false,
            interface: None,
            od: None,
            small: None,
            structured: None,
            rt_counters: None,
        local_shadow_avg: None,
        road_sample_grad: None,
        loop_bounds: None,
        list_words: None,
        words: None,
        short_wind: None,
        short_chain: None,
        group_vote: None,
        vote: false,
        pair_halves: None,
            wide: None,
            intel: None,
        };
        let small = File {
            path: PathBuf::from("nvidia-small/191ecaed66eea3b1.compute.dxil"),
            bytes: vec![4, 3, 2, 1],
            digest_set: false,
            bindings: Vec::new(),
            views: Vec::new(),
            heap: false,
            interface: None,
            od: None,
            small: None,
            structured: None,
            rt_counters: None,
        local_shadow_avg: None,
        road_sample_grad: None,
        loop_bounds: None,
        list_words: None,
        words: None,
        short_wind: None,
        short_chain: None,
        group_vote: None,
        vote: false,
        pair_halves: None,
            wide: None,
            intel: None,
        };
        let o3 = File {
            path: PathBuf::from("191ecaed66eea3b1.compute.dxil"),
            bytes: vec![1, 2, 3, 4],
            digest_set: false,
            bindings: Vec::new(),
            views: Vec::new(),
            heap: false,
            interface: None,
            od: Some(Box::new(od)),
            small: Some(Box::new(small)),
            structured: None,
            rt_counters: None,
        local_shadow_avg: None,
        road_sample_grad: None,
        loop_bounds: None,
        list_words: None,
        words: None,
        short_wind: None,
        short_chain: None,
        group_vote: None,
        vote: false,
        pair_halves: None,
            wide: None,
            intel: None,
        };
        let mut m = HashMap::new();
        m.insert((ReplacementHash::parse(NVIDIA_616_OOM_HASH).unwrap(), NVIDIA_616_OOM_STAGE), o3);

        let d_o3 = hash_files_with_resolver(&m, false, |_, _, f| Some(f));
        let d_small = hash_files_with_resolver(&m, false, |_, _, f| f.small.as_deref());
        let d_od = hash_files_with_resolver(&m, false, |_, _, f| f.od.as_deref());
        let d_skip = hash_files_with_resolver(&m, false, |_, _, _| None);
        assert_ne!(d_o3, d_small);
        assert_ne!(d_o3, d_od);
        assert_ne!(d_o3, d_skip);
        assert_ne!(d_small, d_od);
        assert_ne!(d_small, d_skip);
        assert_ne!(d_od, d_skip);
    }

    /// `structured` is the only value that selects the structured sidecar; every other value
    /// (and `auto`) leaves the choice to `decide_nvidia_shadow_replace`, unchanged. Without the
    /// sidecar the replacement is left out, and the build's digest differs from the others.
    #[test]
    fn structured_shadow_sidecar_is_opt_in_only() {
        assert_eq!(structured_shadow_choice(None, true), None);
        for s in ["auto", "1", "o3", "on", "small", "od", "0", "off", "skip", ""] {
            assert_eq!(structured_shadow_choice(Some(s), true), None, "{s}");
        }
        for s in ["structured", " Structured "] {
            let d = structured_shadow_choice(Some(s), true).expect("structured");
            assert_eq!(d.build, ShadowReplaceBuild::Structured);
            assert_eq!(d.build.as_str(), "structured");
            let m = structured_shadow_choice(Some(s), false).expect("structured");
            assert_eq!(m.build, ShadowReplaceBuild::None);
            assert_eq!(m.reason, STRUCTURED_MISSING);
        }
        let leaf = |name: &str, bytes: Vec<u8>| File {
            path: PathBuf::from(name),
            bytes,
            digest_set: false,
            bindings: Vec::new(),
            views: Vec::new(),
            heap: false,
            interface: None,
            od: None,
            small: None,
            structured: None,
            rt_counters: None,
        local_shadow_avg: None,
        road_sample_grad: None,
        loop_bounds: None,
        list_words: None,
        words: None,
        short_wind: None,
        short_chain: None,
        group_vote: None,
        vote: false,
        pair_halves: None,
            wide: None,
            intel: None,
        };
        let mut o3 = leaf("191ecaed66eea3b1.compute.dxil", vec![1, 2, 3, 4]);
        o3.small = Some(Box::new(leaf("nvidia-small/191ecaed66eea3b1.compute.dxil", vec![4, 3, 2, 1])));
        o3.structured = Some(Box::new(leaf("nvidia-structured/191ecaed66eea3b1.compute.dxil", vec![9, 9, 9, 9])));
        let mut m = HashMap::new();
        m.insert((ReplacementHash::parse(NVIDIA_616_OOM_HASH).unwrap(), NVIDIA_616_OOM_STAGE), o3);
        let d_o3 = hash_files_with_resolver(&m, false, |_, _, f| Some(f));
        let d_small = hash_files_with_resolver(&m, false, |_, _, f| f.small.as_deref());
        let d_structured = hash_files_with_resolver(&m, false, |_, _, f| f.structured.as_deref());
        assert_ne!(d_structured, d_o3);
        assert_ne!(d_structured, d_small);
    }

    #[test]
    fn wide_variant_and_wide_od_sidecar_paths_and_digests() {
        let wide_od = File {
            path: PathBuf::from("heap-2097152/nvidia-od/191ecaed66eea3b1.compute.dxil"),
            bytes: vec![20, 21, 22, 23],
            digest_set: false,
            bindings: Vec::new(),
            views: Vec::new(),
            heap: false,
            interface: None,
            od: None,
            small: None,
            structured: None,
            rt_counters: None,
        local_shadow_avg: None,
        road_sample_grad: None,
        loop_bounds: None,
        list_words: None,
        words: None,
        short_wind: None,
        short_chain: None,
        group_vote: None,
        vote: false,
        pair_halves: None,
            wide: None,
            intel: None,
        };
        let wide_small = File {
            path: PathBuf::from("heap-2097152/nvidia-small/191ecaed66eea3b1.compute.dxil"),
            bytes: vec![30, 31, 32, 33],
            digest_set: false,
            bindings: Vec::new(),
            views: Vec::new(),
            heap: false,
            interface: None,
            od: None,
            small: None,
            structured: None,
            rt_counters: None,
        local_shadow_avg: None,
        road_sample_grad: None,
        loop_bounds: None,
        list_words: None,
        words: None,
        short_wind: None,
        short_chain: None,
        group_vote: None,
        vote: false,
        pair_halves: None,
            wide: None,
            intel: None,
        };
        let wide = File {
            path: PathBuf::from("heap-2097152/191ecaed66eea3b1.compute.dxil"),
            bytes: vec![10, 11, 12, 13],
            digest_set: false,
            bindings: Vec::new(),
            views: Vec::new(),
            heap: false,
            interface: None,
            od: Some(Box::new(wide_od)),
            small: Some(Box::new(wide_small)),
            structured: None,
            rt_counters: None,
        local_shadow_avg: None,
        road_sample_grad: None,
        loop_bounds: None,
        list_words: None,
        words: None,
        short_wind: None,
        short_chain: None,
        group_vote: None,
        vote: false,
        pair_halves: None,
            wide: None,
            intel: None,
        };
        assert_eq!(
            od_sidecar_path(&wide.path),
            PathBuf::from("heap-2097152").join(NVIDIA_OD_SUBDIR).join("191ecaed66eea3b1.compute.dxil")
        );
        assert_eq!(
            small_sidecar_path(&wide.path),
            PathBuf::from("heap-2097152").join(NVIDIA_SMALL_SUBDIR).join("191ecaed66eea3b1.compute.dxil")
        );
        let portable = File {
            path: PathBuf::from("191ecaed66eea3b1.compute.dxil"),
            bytes: vec![1, 2, 3, 4],
            digest_set: false,
            bindings: Vec::new(),
            views: Vec::new(),
            heap: false,
            interface: None,
            od: None,
            small: None,
            structured: None,
            rt_counters: None,
        local_shadow_avg: None,
        road_sample_grad: None,
        loop_bounds: None,
        list_words: None,
        words: None,
        short_wind: None,
        short_chain: None,
        group_vote: None,
        vote: false,
        pair_halves: None,
            wide: Some(Box::new(wide)),
            intel: None,
        };
        let mut m = HashMap::new();
        m.insert((ReplacementHash::parse(NVIDIA_616_OOM_HASH).unwrap(), NVIDIA_616_OOM_STAGE), portable);

        let d_portable = hash_files_with_resolver(&m, false, |_, _, f| Some(f));
        let d_wide = hash_files_with_resolver(&m, false, |_, _, f| f.wide.as_deref());
        let d_wide_od = hash_files_with_resolver(&m, false, |_, _, f| {
            f.wide.as_deref().and_then(|w| w.od.as_deref())
        });
        let d_wide_small = hash_files_with_resolver(&m, false, |_, _, f| {
            f.wide.as_deref().and_then(|w| w.small.as_deref())
        });
        assert_ne!(d_portable, d_wide);
        assert_ne!(d_wide, d_wide_od);
        assert_ne!(d_wide, d_wide_small);
        assert_ne!(d_wide_od, d_wide_small);
        assert_ne!(d_portable, d_wide_od);
    }
}

#[cfg(test)]
mod env_tests {
    use super::{named_folder, off_value};
    use std::ffi::OsStr;
    use std::path::PathBuf;

    #[test]
    fn files_read_side_by_side_come_back_in_their_order() {
        let dir = std::env::temp_dir().join(format!("xiaohu-side-by-side-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for count in [0usize, 3, 100] {
            let paths: Vec<PathBuf> = (0..count).map(|i| dir.join(format!("{i}.bin"))).collect();
            // Every seventh is not there: its error keeps its place.
            for (i, path) in paths.iter().enumerate() {
                let _ = std::fs::remove_file(path);
                if i % 7 != 6 {
                    std::fs::write(path, vec![i as u8; i * 100]).unwrap();
                }
            }
            let read = super::read_side_by_side(paths);
            assert_eq!(read.len(), count);
            for (i, bytes) in read.into_iter().enumerate() {
                match bytes {
                    Ok(bytes) => assert_eq!(bytes, vec![i as u8; i * 100], "file {i} of {count}"),
                    Err(e) => assert!(i % 7 == 6 && e.kind() == std::io::ErrorKind::NotFound, "file {i}: {e}"),
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_off_values_are_read_whatever_their_case_and_spaces() {
        for v in ["0", "off", "none", "OFF", "Off", " None ", "0 "] {
            assert!(off_value(v), "{v:?} turns the replacements off");
        }
        for v in ["1", r"D:\shaders", "offline"] {
            assert!(!off_value(v), "{v:?} is not an off value");
        }
    }

    #[test]
    fn a_named_folder_is_taken_without_the_spaces_around_it() {
        // `set XIAOHU_SHADER_REPLACE=D:\x && xiaohu ...` in cmd keeps the space
        // before `&&`; Windows names never end in a space.
        assert_eq!(named_folder(OsStr::new(r"D:\xiaohu\shader-replace ")), Some(PathBuf::from(r"D:\xiaohu\shader-replace")));
        assert_eq!(named_folder(OsStr::new(r"D:\xiaohu\shader-replace")), Some(PathBuf::from(r"D:\xiaohu\shader-replace")));
        // Only spaces: as if unset, the default folders are looked for.
        assert_eq!(named_folder(OsStr::new("  ")), None);
    }

    /// NVIDIA's drivers return old root constants for some reads at a constant row in graphics
    /// stages (`xiaohu_shader` `USER_ZERO`): a graphics replacement for them reads its tables at
    /// a row with the host's zero added, as the translation does.
    #[test]
    fn nvidia_graphics_replacements_read_their_tables_with_the_hosts_zero() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace");
        let mut read = 0;
        for hash in super::NVIDIA_ONLY {
            for stage in ["pixel", "mesh"] {
                let Ok(source) = std::fs::read_to_string(dir.join(format!("{hash}.{stage}.hlsl"))) else {
                    continue;
                };
                // The other mesh programs take theirs from a shared include. (`XIAOHU_USER_DATA` is the
                // same declaration in the ordinary build, `list_words.hlsli`.)
                if source.contains("cbuffer UserData") || source.contains("\nXIAOHU_USER_DATA(") {
                    read += 1;
                    assert!(source.contains("XIAOHU_HOST_ZERO("), "{hash}.{stage}: root constants at a constant row");
                }
            }
        }
        assert!(read >= 15, "{read}");
        let composite = std::fs::read_to_string(dir.join("6318f669e4f17d65.pixel.hlsl")).expect("the composite");
        assert!(composite.contains("uint tableA = ud[row].x;") && composite.contains("uint tableB = ud[row].y;"));
        assert!(!composite.contains("= ud[2].x;"));
    }

    #[test]
    fn purple_outline_shaders_sanitize_math_and_gate_has_obj() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace");
        let ps = std::fs::read_to_string(dir.join("7c649c422f6208e4.pixel.hlsl"))
            .expect("read 7c649c422f6208e4.pixel.hlsl");
        assert!(ps.contains("isfinite(_c3087) ? _c3087 : 0.0f"));
        assert!(ps.contains("isfinite(_c3088) ? _c3088 : 0.0f"));
        assert!(ps.contains("isfinite(_c3086) ? _c3086 : 0.0f"));
        assert!(!ps.contains("max(_c3087, 0.0f)"));
        assert!(!ps.contains("max(_c3088, 0.0f)"));
        assert!(!ps.contains("max(_c3086, 0.0f)"));
        assert!(ps.contains("safe_log2(_201)"));

        for name in ["b96880482a17f632.compute.hlsl", "c4183d3cbee28e8e.compute.hlsl"] {
            let cs = std::fs::read_to_string(dir.join(name)).expect("read compute shader");
            assert!(cs.contains("has_obj = (vis.y & 0xffffu) != 0u"));
            assert!(!cs.contains("has_obj ? uav("));
            assert!(!cs.contains("1e-12f"));
            assert!(cs.contains("isfinite("));
        }

        let cs_classify = std::fs::read_to_string(dir.join("b96880482a17f632.compute.hlsl"))
            .expect("read b96880482a17f632.compute.hlsl");
        assert!(cs_classify.contains("if (vis.y == 0u || !has_obj) return false;"));

        let cs_resolve = std::fs::read_to_string(dir.join("c4183d3cbee28e8e.compute.hlsl"))
            .expect("read c4183d3cbee28e8e.compute.hlsl");
        assert!(cs_resolve.contains("if (has_obj) {"));
        assert!(cs_resolve.contains("safe_rsqrt("));
        assert!(cs_resolve.contains("safe_sqrt("));

        let safe_rsqrt = |l: f32| -> f32 {
            let r = if l > 0.0 && l.is_finite() { l.sqrt().recip() } else { 0.0 };
            if r.is_finite() { r } else { 0.0 }
        };
        assert!((safe_rsqrt(1e-20_f32) - 1e10_f32).abs() < 1.0);
        for bad in [0.0_f32, -0.0_f32, -1.0_f32, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(safe_rsqrt(bad).to_bits(), 0);
        }

        let sanitize_lut_input = |v: f32| -> f32 {
            let c = if v.is_finite() { v } else { 0.0 };
            let x = 0.003105052_f32 + c;
            if x > 0.0 && x.is_finite() { x.log2() } else { -126.0 }
        };
        assert!((sanitize_lut_input(-0.001_f32) - (0.002105052_f32).log2()).abs() < 1e-6);
        assert_eq!(sanitize_lut_input(-0.01_f32).to_bits(), (-126.0_f32).to_bits());
        assert!(sanitize_lut_input(f32::NAN).is_finite());
        assert!(sanitize_lut_input(f32::INFINITY).is_finite());
    }

    #[test]
    fn rt_counters_switch_parsing_and_sidecar_check() {
        for off in [None, Some(""), Some("  "), Some("0"), Some(" 0 "), Some("off"), Some("OFF"), Some("false"), Some("no")] {
            assert!(!super::parse_rt_counters_switch(off), "{off:?} must disable RT counters");
        }
        for on in [Some("1"), Some(" 1 "), Some("on"), Some("ON"), Some("true"), Some("yes")] {
            assert!(super::parse_rt_counters_switch(on), "{on:?} must enable RT counters");
        }
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace");
        for name in [
            "08e50a381bf0a55d.compute.hlsl",
            "0fa0a1fcb90a8d21.compute.hlsl",
            "381ef16494cc782d.compute.hlsl",
            "41d9434155880e8a.compute.hlsl",
            "6d7fe7745ab9c6d8.compute.hlsl",
            "8e5d070d8d4793ea.compute.hlsl",
        ] {
            let src = std::fs::read_to_string(dir.join(name)).expect(name);
            assert!(
                src.contains("#if defined(XIAOHU_RT_COUNTERS) && XIAOHU_RT_COUNTERS"),
                "{name} must guard diagnostic rt_count behind XIAOHU_RT_COUNTERS"
            );
        }
    }

    #[test]
    fn all_replacement_ray_queries_skip_procedural_primitives() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace");
        let mut checked = 0usize;
        for entry in std::fs::read_dir(&dir).expect("read shaders/replace").flatten() {
            let path = entry.path();
            if !matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("hlsl" | "hlsli")
            ) {
                continue;
            }
            let src = std::fs::read_to_string(&path).expect("read replacement source");
            for (idx, line) in src.lines().enumerate() {
                let trimmed = line.trim();
                if trimmed.starts_with("//") {
                    continue;
                }
                if let Some(pos) = trimmed.find("RayQuery<") {
                    let tail = &trimmed[pos..];
                    let end = tail.find('>').expect("single-line RayQuery<...>");
                    let flags = &tail[..=end];
                    assert!(
                        flags.contains("RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES"),
                        "{}:{} missing RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES: {flags}",
                        path.display(),
                        idx + 1
                    );
                    checked += 1;
                }
            }
        }
        assert!(checked >= 300, "expected >= 300 RayQuery declarations, saw {checked}");
    }

    #[test]
    fn all_replacement_committed_getters_are_branch_guarded_under_committed_guard() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace");
        let mut checked_files = 0usize;
        let mut checked_getters = 0usize;
        for entry in std::fs::read_dir(&dir).expect("read shaders/replace").flatten() {
            let path = entry.path();
            if !matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("hlsl" | "hlsli")
            ) {
                continue;
            }
            let src = std::fs::read_to_string(&path).expect("read replacement source");
            // Evaluate preprocessor branches with XIAOHU_COMMITTED_GUARD defined.
            let mut active: Vec<&str> = Vec::new();
            let mut stack: Vec<(bool, bool)> = Vec::new();
            let mut cur = true;
            for line in src.lines() {
                let t = line.trim();
                if t.starts_with("#ifndef XIAOHU_COMMITTED_GUARD") {
                    stack.push((cur, false));
                    cur = false;
                    continue;
                }
                if t.starts_with("#ifdef XIAOHU_COMMITTED_GUARD") {
                    stack.push((cur, true));
                    continue;
                }
                if t.starts_with("#else") && !stack.is_empty() {
                    let (parent, was_ifdef) = stack.pop().unwrap();
                    let now_ifdef = !was_ifdef;
                    stack.push((parent, now_ifdef));
                    cur = parent && now_ifdef;
                    continue;
                }
                if t.starts_with("#endif") && !stack.is_empty() {
                    cur = stack.pop().unwrap().0;
                    continue;
                }
                if cur {
                    active.push(line);
                }
            }
            let mut file_getters = 0usize;
            for (i, line) in active.iter().enumerate() {
                let t = line.trim();
                if t.starts_with("//") {
                    continue;
                }
                let is_getter = [
                    ".CommittedTriangle",
                    ".CommittedInstance",
                    ".CommittedGeometry",
                    ".CommittedPrimitive",
                    ".CommittedObject",
                ]
                .iter()
                .any(|pat| t.contains(pat));
                if is_getter {
                    file_getters += 1;
                    let start = i.saturating_sub(16);
                    let has_branch = active[start..=i]
                        .iter()
                        .any(|prev| !prev.trim().starts_with("//") && prev.contains("[branch]"));
                    assert!(
                        has_branch,
                        "{}:{} committed getter lacks [branch] under XIAOHU_COMMITTED_GUARD: {t}",
                        path.display(),
                        i + 1
                    );
                }
            }
            if file_getters > 0 {
                assert!(
                    src.contains("XIAOHU_COMMITTED_GUARD"),
                    "{} has {file_getters} Committed* getters but lacks XIAOHU_COMMITTED_GUARD",
                    path.display()
                );
                checked_files += 1;
                checked_getters += file_getters;
            }
        }
        assert!(checked_files >= 50, "expected >= 50 guarded replacement files, saw {checked_files}");
        assert!(checked_getters >= 1000, "expected >= 1000 guarded getters, saw {checked_getters}");
    }

    /// The candidates were proven on NVIDIA's waves of 32 alone, so each of them is left out
    /// on another maker's card.
    #[test]
    fn candidate_replacements_are_for_nvidia_only() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace-candidates");
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return;
        };
        for name in entries.flatten().filter_map(|e| e.file_name().into_string().ok()) {
            if let Some((hash, "compute.hlsl" | "pixel.hlsl" | "mesh.hlsl")) = name.split_once('.') {
                assert!(super::NVIDIA_ONLY.contains(&hash), "{name}");
            }
        }
    }

    #[test]
    fn replace_candidates_switch_and_overlay() {
        for off in [
            None,
            Some(""),
            Some("  "),
            Some("0"),
            Some(" 0 "),
            Some("off"),
            Some("OFF"),
            Some("false"),
            Some("no"),
        ] {
            assert!(
                !super::parse_replace_candidates_switch(off),
                "{off:?} must keep candidates off"
            );
        }
        for on in [Some("1"), Some(" 1 "), Some("on"), Some("ON"), Some("true"), Some("yes")] {
            assert!(
                super::parse_replace_candidates_switch(on),
                "{on:?} must enable candidates"
            );
        }

        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "xiaohu-shader-candidates-{}-{unique}",
            std::process::id()
        ));
        let cand_dir = dir.join(super::CANDIDATES_SUBDIR);
        let cand_wide = cand_dir.join("heap-2097152");
        std::fs::create_dir_all(&cand_wide).unwrap();
        struct Fixture(std::path::PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _fixture = Fixture(dir.clone());

        let sources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace-candidates");
        if !sources.join("adc5c689b0552cc2.mesh.hlsl").is_file() {
            // No candidate sources in this tree (a release ships none): nothing to compile and load.
            return;
        }
        let dxc = std::env::var_os("DXC")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                let kits = std::path::Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
                std::fs::read_dir(kits)
                    .ok()?
                    .filter_map(Result::ok)
                    .map(|entry| entry.path().join("x64/dxc.exe"))
                    .filter(|exe| exe.is_file())
                    .max()
            })
            .unwrap_or_else(|| std::path::PathBuf::from("dxc"));

        let id_off_empty = super::folder_identity_with(&dir, false);
        let id_on_empty = super::folder_identity_with(&dir, true);

        let expected_names = ["adc5c689b0552cc2.mesh", "89a622617919c92a.mesh"];
        for name in expected_names {
            let src = sources.join(format!("{name}.hlsl"));
            for (out_dir, heap) in [(&cand_dir, "1000000u"), (&cand_wide, "2097152u")] {
                let out_path = out_dir.join(format!("{name}.dxil"));
                let output = std::process::Command::new(&dxc)
                    .args([
                        "-nologo",
                        "-T",
                        "ms_6_6",
                        "-E",
                        "main",
                        "-HV",
                        "2021",
                        "-O3",
                        "-Qstrip_reflect",
                        "-Qstrip_debug",
                        &format!("-DXIAOHU_VIEW_HEAP_SIZE={heap}"),
                    ])
                    .arg(&src)
                    .arg("-Fo")
                    .arg(&out_path)
                    .output()
                    .expect("start dxc for candidate fixture");
                assert!(
                    output.status.success(),
                    "{}: {}",
                    src.display(),
                    String::from_utf8_lossy(&output.stderr)
                );
            }
        }

        // Default off: folder identity ignores candidates/ and read_with_candidates(false) skips them.
        assert_eq!(super::folder_identity_with(&dir, false), id_off_empty);
        assert_ne!(super::folder_identity_with(&dir, true), id_on_empty);
        let off_loaded = super::read_with_candidates(&dir, false, false).expect("read off");
        assert!(off_loaded.is_empty(), "candidates must stay off by default");

        // Opt-in on: both mesh candidates and their 2M-heap wide variants load with 0 refusals.
        let before_refused = super::REFUSED.load(std::sync::atomic::Ordering::Relaxed);
        let on_loaded = super::read_with_candidates(&dir, true, false).expect("read on");
        let added_refused = super::REFUSED.load(std::sync::atomic::Ordering::Relaxed) - before_refused;
        assert_eq!(added_refused, 0, "expected 0 refused candidate shaders");
        assert_eq!(on_loaded.len(), 2);
        for hash in ["adc5c689b0552cc2", "89a622617919c92a"] {
            let f = on_loaded
                .get(&(hash.to_owned(), "mesh"))
                .unwrap_or_else(|| panic!("missing candidate {hash}.mesh"));
            assert!(!f.is_rt());
            assert!(f.wide.is_some(), "{hash}.mesh must have 2M-heap wide variant");
        }
    }

    #[test]
    fn the_road_replacement_follows_its_own_switch_before_the_translators() {
        use super::road_sample_grad_of;
        assert!(!road_sample_grad_of(None, false), "off by default");
        assert!(road_sample_grad_of(Some(true), false), "without the translator's half");
        assert!(road_sample_grad_of(None, true));
        assert!(!road_sample_grad_of(Some(false), true));
    }

    #[test]
    fn local_shadow_avg_and_road_sample_grad_sources_and_default_off_identity() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace");
        for name in ["b1eb5db361c10621.compute.hlsl", "c07823591d4c66c0.compute.hlsl"] {
            let src = std::fs::read_to_string(dir.join(name)).expect(name);
            assert!(
                src.contains("#ifdef XIAOHU_LOCAL_SHADOW_AVG"),
                "{name} must guard /9.0f average behind XIAOHU_LOCAL_SHADOW_AVG"
            );
            assert!(src.contains("1.0f / 9.0f"), "{name} must divide 9-sample sum by 9");
        }
        let road = std::fs::read_to_string(dir.join("d4f7cbbbf181e452.pixel.hlsl"))
            .expect("d4f7cbbbf181e452.pixel.hlsl");
        assert!(
            road.contains("#ifdef XIAOHU_ROAD_SAMPLE_GRAD"),
            "d4f7cbbbf181e452.pixel.hlsl must guard SampleGrad behind XIAOHU_ROAD_SAMPLE_GRAD"
        );
        assert!(
            road.matches("SampleGrad(").count() == 4,
            "expected 4 SampleGrad calls for the 4 road normal layers"
        );

        // Sidecar subfolders must NOT alter folder_identity_with when both switches are OFF (default).
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!(
            "xiaohu-shader-v9-sidecars-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        struct Clean(std::path::PathBuf);
        impl Drop for Clean {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _clean = Clean(tmp.clone());

        let base_id = super::folder_identity_with(&tmp, false);
        std::fs::create_dir_all(tmp.join(super::LOCAL_SHADOW_AVG_SUBDIR)).unwrap();
        std::fs::create_dir_all(tmp.join(super::ROAD_SAMPLE_GRAD_SUBDIR)).unwrap();
        std::fs::write(
            tmp.join(super::LOCAL_SHADOW_AVG_SUBDIR).join("b1eb5db361c10621.compute.dxil"),
            b"fake-dxil-shadow",
        )
        .unwrap();
        std::fs::write(
            tmp.join(super::ROAD_SAMPLE_GRAD_SUBDIR).join("d4f7cbbbf181e452.pixel.dxil"),
            b"fake-dxil-road",
        )
        .unwrap();
        assert_eq!(
            super::folder_identity_with(&tmp, false),
            base_id,
            "sidecar folders must not change folder identity when their switches are OFF"
        );
    }

    /// The sources that read a loop's number of turns from title memory, and how many caps each has.
    const COUNTS_FROM_MEMORY: [(&str, usize); 11] = [
        ("07fb4c723c4241ed", 1),
        ("1aa247ed3653b616", 1),
        ("2561af9577c47289", 1),
        ("6871d6e4b3ac9a10", 1),
        ("7c1419b5888b6d38", 2),
        ("926c46bab3b86bd6", 1),
        ("a10179ab7eda0dc3", 1),
        ("a1bf269d5b19f025", 1),
        ("d3c330847c597f3c", 2),
        ("d72397c79be4bd1a", 1),
        ("ecbdc68c0c21db6f", 2),
    ];

    /// Each caps the count by the shared macros, which are their bare argument in the ordinary
    /// build, and no other source is built into `loop-bounds/`.
    #[test]
    fn counts_read_from_memory_have_a_capped_build() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace");
        let header = std::fs::read_to_string(dir.join("loop_bounds.hlsli")).unwrap();
        let (capped, plain) = header.split_once("#else").unwrap();
        assert!(capped.contains("#ifdef XIAOHU_LOOP_BOUNDS"));
        assert!(capped.contains("#define XIAOHU_AT_MOST(n, most) min((n), (most))"));
        assert!(capped.contains("#define XIAOHU_AT_LEAST(n, least) max((n), (least))"));
        assert!(plain.contains("#define XIAOHU_AT_MOST(n, most) (n)"));
        assert!(plain.contains("#define XIAOHU_AT_LEAST(n, least) (n)"));

        let mut found = Vec::new();
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let name = entry.file_name().into_string().unwrap();
            if !name.ends_with(".hlsl") {
                continue;
            }
            let source = std::fs::read_to_string(entry.path()).unwrap();
            let caps = source.matches("XIAOHU_AT_MOST(").count() + source.matches("XIAOHU_AT_LEAST(").count();
            let included = source.lines().any(|line| line.trim() == "#include \"loop_bounds.hlsli\"");
            assert_eq!(included, caps != 0, "{name}");
            if included {
                found.push((name.split('.').next().unwrap().to_owned(), caps));
            }
        }
        found.sort();
        let listed: Vec<(String, usize)> = COUNTS_FROM_MEMORY.iter().map(|&(h, n)| (h.to_owned(), n)).collect();
        assert_eq!(found, listed);
    }

    #[test]
    fn capped_builds_are_the_default_on_intel_alone() {
        use super::loop_bounds_for;
        for vendor in [None, Some(0x10de), Some(0x1002), Some(0x8086)] {
            let intel = vendor == Some(0x8086);
            assert_eq!(loop_bounds_for(None, || vendor, || false), intel, "{vendor:?}");
            assert!(!loop_bounds_for(None, || vendor, || true), "{vendor:?} under Wine");
            assert!(loop_bounds_for(Some(true), || vendor, || true));
            assert!(!loop_bounds_for(Some(false), || vendor, || false));
        }
    }

    #[test]
    fn short_chains_are_asked_for_whole_or_by_hash() {
        use super::ShortChain;
        for off in [None, Some(""), Some(" 0 "), Some("off"), Some("No"), Some(",")] {
            assert!(!ShortChain::parse(off).any(), "{off:?}");
            assert!(!ShortChain::parse(off).takes("adc5c689b0552cc2"));
        }
        assert!(ShortChain::parse(Some("1")).takes("adc5c689b0552cc2"));
        let some = ShortChain::parse(Some("ADC5, fd08"));
        assert!(some.takes("adc5c689b0552cc2") && some.takes("fd08d25a8c755b78"));
        assert!(!some.takes("89a622617919c92a"));
        assert_eq!(some.asked(), "adc5,fd08");
    }

    /// Two programs go together or not at all, and only for the code their files hold.
    #[test]
    fn pairs_are_taken_whole() {
        fn file(bytes: &[u8], pair: Option<&[u8]>) -> super::File {
            super::File {
                path: std::path::PathBuf::from("x.dxil"),
                bytes: bytes.to_vec(),
                digest_set: false,
                bindings: Vec::new(),
                views: Vec::new(),
                heap: false,
                interface: None,
                od: None,
                small: None,
                structured: None,
                rt_counters: None,
                local_shadow_avg: None,
                road_sample_grad: None,
                loop_bounds: None,
                list_words: None,
                words: None,
                short_wind: None,
                group_vote: None,
        vote: false,
                short_chain: None,
                pair_halves: pair.map(|p| Box::new(file(p, None))),
                wide: None,
                intel: None,
            }
        }
        let (mesh, pixel, alone) = (file(&[1], Some(&[11])), file(&[2], Some(&[12])), file(&[3], None));
        let [m, p] = super::pair_of((&mesh, &[1]), (&pixel, &[2])).unwrap();
        assert_eq!((&m.bytes[..], &p.bytes[..]), (&[11][..], &[12][..]));
        assert!(super::pair_of((&mesh, &[1]), (&alone, &[3])).is_none(), "another pixel program");
        assert!(super::pair_of((&alone, &[3]), (&pixel, &[2])).is_none(), "another mesh program");
        assert!(super::pair_of((&mesh, &[9]), (&pixel, &[2])).is_none(), "the translation's code");
        assert!(super::pair_of((&mesh, &[1]), (&pixel, &[9])).is_none(), "the translation's code");
    }

    /// The sources that name the pair's define: two mesh programs and the one pixel program that
    /// takes what they send.
    #[test]
    fn pair_builds_are_two_mesh_programs_and_their_pixel_program() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace");
        let named = |define: &str| {
            let mut found: Vec<String> = std::fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .map(|e| e.file_name().into_string().unwrap())
                .filter(|n| n.ends_with(".hlsl") && std::fs::read_to_string(dir.join(n)).unwrap().contains(define))
                .collect();
            found.sort();
            found
        };
        let meshes = ["18bbb989c875c8fb.mesh.hlsl", "fd08d25a8c755b78.mesh.hlsl"];
        assert_eq!(named("XIAOHU_PAIR_HALVES"), [meshes[0], "2af15279e972b948.pixel.hlsl", meshes[1]]);
        assert_eq!(named("XIAOHU_SHORT_PAIR"), meshes);
    }

    /// The four programs that have such a build name its define themselves (the build looks in the
    /// `.hlsl` alone), and it stands between the ordinary `main` and the other.
    #[test]
    fn short_chain_builds_are_the_four_mesh_programs() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace");
        let mut found = Vec::new();
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let name = entry.file_name().into_string().unwrap();
            if name.ends_with(".hlsl") && std::fs::read_to_string(entry.path()).unwrap().contains("XIAOHU_SHORT_CHAIN") {
                found.push(name);
            }
        }
        found.sort();
        assert_eq!(
            found,
            [
                "18bbb989c875c8fb.mesh.hlsl",
                "89a622617919c92a.mesh.hlsl",
                "adc5c689b0552cc2.mesh.hlsl",
                "fd08d25a8c755b78.mesh.hlsl"
            ]
        );
        for (common, short) in [
            ("world_mesh_common.hlsli", "#include \"world_mesh_short.hlsli\""),
            ("foliage_mesh_common.hlsli", "#include \"foliage_mesh_short.hlsli\""),
        ] {
            let source = std::fs::read_to_string(dir.join(common)).unwrap().replace("\r\n", "\n");
            assert!(source.contains(&format!("#ifdef XIAOHU_SHORT_CHAIN\n{short}\n#else\n")), "{common}");
        }
    }

    /// Where they are off, builds that only lie there change neither the folder's identity nor,
    /// with it, the pipelines kept from the last run.
    #[test]
    fn capped_builds_are_not_taken_unasked() {
        if super::loop_bounds_enabled() || crate::group_vote::enabled() {
            return; // an Intel card, or asked for
        }
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("xiaohu-loop-bounds-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        struct Clean(std::path::PathBuf);
        impl Drop for Clean {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _clean = Clean(tmp.clone());
        let before = super::folder_identity_with(&tmp, false);
        let builds = tmp.join(super::LOOP_BOUNDS_SUBDIR);
        std::fs::create_dir_all(&builds).unwrap();
        std::fs::write(builds.join("07fb4c723c4241ed.compute.dxil"), b"not dxil").unwrap();
        let votes = tmp.join(super::GROUP_VOTE_SUBDIR);
        std::fs::create_dir_all(&votes).unwrap();
        std::fs::write(votes.join("89a622617919c92a.mesh.dxil"), b"not dxil").unwrap();
        assert_eq!(super::folder_identity_with(&tmp, false), before);
    }

    /// The two foliage programs of the sun's shadow maps have a `short-wind/` build and no other
    /// source has; without the define their shared code is what it was.
    #[test]
    fn short_wind_builds_are_the_shadow_foliage_alone() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace");
        let mut found = Vec::new();
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let name = entry.file_name().into_string().unwrap();
            if name.ends_with(".hlsl")
                && std::fs::read_to_string(entry.path())
                    .unwrap()
                    .lines()
                    .any(|line| line.trim() == "#include \"short_wind.hlsli\"")
            {
                found.push(name);
            }
        }
        found.sort();
        assert_eq!(found, ["9b330a4c15bc3e97.mesh.hlsl", "ff2afa5e9a460ff0.mesh.hlsl"]);

        let shared = std::fs::read_to_string(dir.join("cascade_foliage_mesh_common.hlsli")).unwrap();
        // Which side of the define a line is on; `None` outside, and for the file's other conditions.
        let (mut plain, mut short) = (String::new(), String::new());
        let mut open: Vec<Option<bool>> = Vec::new();
        for line in shared.lines().map(str::trim) {
            if line.starts_with("#if") {
                open.push(match line {
                    "#ifdef XIAOHU_SHORT_WIND" => Some(true),
                    "#ifndef XIAOHU_SHORT_WIND" => Some(false),
                    _ => None,
                });
            } else if line.starts_with("#else") {
                let last = open.last_mut().unwrap();
                *last = last.map(|on| !on);
            } else if line.starts_with("#endif") {
                open.pop().unwrap();
            } else if open.contains(&Some(true)) {
                short.push_str(line);
            } else {
                plain.push_str(line);
            }
        }
        assert!(open.is_empty());
        for word in ["trunkOnly", "sideBySide", "WaveReadLaneAt"] {
            assert!(short.contains(word), "{word}");
            assert!(!plain.contains(word), "{word}");
        }
    }

    #[test]
    fn guarded_list_is_sorted_and_missing_guarded_build_falls_back_to_translation() {
        fn file(intel: Option<super::File>, wide: bool) -> super::File {
            super::File {
                path: std::path::PathBuf::from("x.compute.dxil"),
                bytes: vec![1],
                digest_set: false,
                bindings: Vec::new(),
                views: Vec::new(),
                heap: false,
                interface: None,
                od: None,
                small: None,
                structured: None,
                rt_counters: None,
                local_shadow_avg: None,
                road_sample_grad: None,
                loop_bounds: None,
        list_words: None,
        words: None,
                short_wind: None,
                short_chain: None,
                group_vote: None,
        vote: false,
                pair_halves: None,
                wide: wide.then(|| Box::new(file(None, false))),
                intel: intel.map(Box::new),
            }
        }

        assert!(super::GUARDED.windows(2).all(|w| w[0] < w[1]));
        assert!(super::needs_committed_guard("3592426e3e9142d8"));
        assert!(!super::needs_committed_guard("0123456789abcdef"));

        let guarded = super::GUARDED[0];
        let plain_only = file(None, true);
        assert!(super::host_build(guarded, &plain_only, true).is_none());
        assert!(std::ptr::eq(
            super::host_build(guarded, &plain_only, false).unwrap(),
            &plain_only
        ));
        assert!(std::ptr::eq(
            super::host_build("0123456789abcdef", &plain_only, true).unwrap(),
            &plain_only
        ));

        let both = file(Some(file(None, false)), true);
        let taken = super::host_build(guarded, &both, true).unwrap();
        assert!(std::ptr::eq(taken, both.intel.as_deref().unwrap()));
        assert!(taken.wide.is_none(), "guarded build without wide must not take plain wide");

        // The counters are in the plain build alone: a card that takes the
        // guarded one counts nothing, nor one that runs the translation.
        let mut counting = file(Some(file(None, true)), true);
        assert!(!super::counts_here(guarded, &counting, false, false));
        counting.rt_counters = Some(Box::new(file(None, false)));
        counting.wide.as_mut().unwrap().rt_counters = Some(Box::new(file(None, false)));
        assert!(super::counts_here(guarded, &counting, false, false));
        assert!(!super::counts_here(guarded, &counting, true, false));
        assert!(super::counts_here(super::RAY_BIN_COUNTERS[0], &counting, false, false));
        assert!(!super::counts_here(super::RAY_BIN_COUNTERS[0], &counting, false, true));

        let complete = file(Some(file(None, true)), true);
        let taken = super::host_build(guarded, &complete, true).unwrap();
        assert!(std::ptr::eq(
            taken.wide.as_deref().unwrap(),
            complete.intel.as_deref().unwrap().wide.as_deref().unwrap()
        ));
    }

    #[test]
    fn vote_build_flag_does_not_depend_on_parent_directory_name() {
        let mut f = super::File {
            path: std::path::PathBuf::from("group-vote/6318f669e4f17d65.pixel.dxil"),
            bytes: vec![1],
            digest_set: false,
            bindings: Vec::new(),
            views: Vec::new(),
            heap: false,
            interface: None,
            od: None,
            small: None,
            structured: None,
            rt_counters: None,
            local_shadow_avg: None,
            road_sample_grad: None,
            loop_bounds: None,
            list_words: None,
            words: None,
            short_wind: None,
            short_chain: None,
            group_vote: None,
            vote: false,
            pair_halves: None,
            wide: None,
            intel: None,
        };
        assert!(!super::is_vote_build(&f), "custom dir named group-vote must not rewrite USER_ZERO");
        f.vote = true;
        assert!(super::is_vote_build(&f));
    }

    #[test]
    fn pair_of_refuses_structure_kind_mismatch() {
        let binding = |structure: bool| super::Binding {
            kind: 4,
            space: 1,
            lower: 252,
            upper: 252,
            structure,
        };
        let make = |bytes: &[u8], bindings: Vec<super::Binding>, pair: Option<super::File>| super::File {
            path: std::path::PathBuf::from("x.dxil"),
            bytes: bytes.to_vec(),
            digest_set: false,
            bindings,
            views: Vec::new(),
            heap: false,
            interface: None,
            od: None,
            small: None,
            structured: None,
            rt_counters: None,
            local_shadow_avg: None,
            road_sample_grad: None,
            loop_bounds: None,
            list_words: None,
            words: None,
            short_wind: None,
            short_chain: None,
            group_vote: None,
            vote: false,
            pair_halves: pair.map(Box::new),
            wide: None,
            intel: None,
        };
        let mesh_ok = make(&[1], vec![binding(false)], Some(make(&[11], vec![binding(false)], None)));
        let pixel_bad = make(&[2], vec![binding(false)], Some(make(&[12], vec![binding(true)], None)));
        let pixel_ok = make(&[2], vec![binding(false)], Some(make(&[12], vec![binding(false)], None)));
        assert!(super::pair_of((&mesh_ok, &[1]), (&pixel_bad, &[2])).is_none());
        assert!(super::pair_of((&mesh_ok, &[1]), (&pixel_ok, &[2])).is_some());
    }

    #[test]
    fn match_mode_switch_defaults_off_and_parses_values() {
        use super::{MatchMode, parse_match_mode};
        for off in [None, Some(""), Some(" 0 "), Some("off"), Some("FALSE"), Some("no"), Some("bogus")] {
            assert_eq!(parse_match_mode(off), MatchMode::Off, "{off:?}");
        }
        for bundled in [Some("1"), Some("on"), Some("TRUE"), Some("yes"), Some("bundled"), Some(" BUNDLED ")] {
            assert_eq!(parse_match_mode(bundled), MatchMode::Bundled, "{bundled:?}");
        }
        for strict in [Some("strict"), Some(" STRICT "), Some("all")] {
            assert_eq!(parse_match_mode(strict), MatchMode::Strict, "{strict:?}");
        }
    }

    #[test]
    fn build_manifest_refuses_stray_and_stale_replacement_files() {
        let good_bytes = b"valid-build-dxil-bytes";
        let stale_bytes = b"older-build-dxil-bytes";
        let good_hash = *blake3::hash(good_bytes).as_bytes();
        let entries: &[(&str, [u8; 32])] = &[
            ("002e93a6cc2aa355.compute.dxil", good_hash),
            ("heap-2097152/002e93a6cc2aa355.compute.dxil", good_hash),
        ];
        // Matching path and digest pass.
        assert!(super::verify_manifest_entry("002e93a6cc2aa355.compute.dxil", good_bytes, entries).is_ok());
        assert!(super::verify_manifest_entry("heap-2097152/002e93a6cc2aa355.compute.dxil", good_bytes, entries).is_ok());
        // Stray file not in manifest is refused.
        let stray = super::verify_manifest_entry("0908c3a85098c08c.compute.dxil", good_bytes, entries)
            .expect_err("stray shader must be refused");
        assert!(stray.contains("does not belong to this build"));
        // Matching filename with stale bytes is refused.
        let stale = super::verify_manifest_entry("002e93a6cc2aa355.compute.dxil", stale_bytes, entries)
            .expect_err("stale shader must be refused");
        assert!(stale.contains("does not match this build's digest"));

        // End-to-end folder read: a stray `.dxil` file is refused before container parsing.
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("xiaohu-manifest-guard-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("0908c3a85098c08c.compute.dxil"), good_bytes).unwrap();
        let before = super::REFUSED.load(std::sync::atomic::Ordering::Relaxed);
        let manifest = super::ExpectedManifest { root: &dir, entries };
        let loaded = super::read_with_candidates_checked(&dir, false, true, Some(manifest)).unwrap();
        let refused = super::REFUSED.load(std::sync::atomic::Ordering::Relaxed) - before;
        let _ = std::fs::remove_dir_all(&dir);
        assert!(loaded.is_empty());
        assert_eq!(refused, 1);
    }
}
