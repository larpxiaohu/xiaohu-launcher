//! `xiaohu`: the Xiaohu command-line front end.
//!
//! Every command reads the user's own files and writes only to stdout or to
//! the user's cache/data/logs directories (outside the repository).

/// `println!` and `eprintln!` for this crate, over `xiaohu_core::out`: the
/// standard ones panic when the write fails (a closed pipe, a full disk),
/// which from a hook the title calls ends the game. Defined before the
/// modules, so every one of them says its lines through these. (Tests
/// keep the standard ones, whose lines the test harness captures.)
#[cfg(not(test))]
macro_rules! println {
    ($($line:tt)*) => {
        ::xiaohu_core::out::stdout(format_args!($($line)*))
    };
}
// (In some builds only the tests say a line to the standard error.)
#[cfg(not(test))]
#[allow(unused_macros)]
macro_rules! eprintln {
    ($($line:tt)*) => {
        ::xiaohu_core::out::stderr(format_args!($($line)*))
    };
}

mod advisor;
mod agility;
mod amd_try;
mod amdnr;
mod bare_vehicle;
mod bvh_batch;
mod census;
mod console_mode;
mod copyback;
mod driver_cache_ahead;
mod face_net;
mod full_pool;
mod fgtools;
mod header;
mod heap_events;
mod hooks;
mod lighting_after_prepass;
mod load_polls;
mod loading_screen;
mod load_tip;
mod load_tip_trace;
mod saved_place;
mod script_natives;
#[cfg(test)]
mod hook_bytes;
mod host_name;
mod in_effect;
mod inspect;
mod keepawake;
mod launch_gate;
mod mips;
#[cfg(windows)]
mod mod_api;
mod mods;
mod native_scene;
#[cfg(windows)]
mod nvprofile;
mod own_log;
mod phone_light;
#[cfg(windows)]
mod p1_ops;
mod pieces;
mod playthrough_cmd;
mod preload;
mod privacy;
mod process_priority;
mod puddle_map;
mod instance_room;
mod material_room;
mod record_room;
mod ring_wait;
mod road_ahead;
mod run;
mod save_import;
mod saved_framegen;
mod shader;
mod stale_job;
mod start_priority;
mod structure_room;
mod subrender;
mod subrender_async;
mod sunshadow;
#[cfg(windows)]
mod tdr_cmd;
mod texture_room;
mod test_drive;
mod translate;
mod wait_events;
mod wine_start;
mod water_rest;
mod wind_grid;
mod ziplogs;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};

use crate::advisor::{HardwareInfo, VramTier};

// Diagnostics count allocations through the selected release allocator.
#[cfg(feature = "mimalloc")]
use mimalloc::MiMalloc as HeapBackend;
#[cfg(all(feature = "diagnostics", not(feature = "mimalloc")))]
use std::alloc::System as HeapBackend;

#[cfg(feature = "diagnostics")]
#[global_allocator]
static HEAP: xiaohu_gpu::Counting<HeapBackend> = xiaohu_gpu::Counting(HeapBackend);

#[cfg(all(feature = "mimalloc", not(feature = "diagnostics")))]
#[global_allocator]
static HEAP: HeapBackend = HeapBackend;

/// Default Xbox Series title executable name searched by `xiaohu play`.
const DEFAULT_GAME_EXE: &str = "game_scarlett_master.exe";

include!(concat!(env!("OUT_DIR"), "/shader_replace_manifest.rs"));

fn cli_about() -> String {
    format!(
        "{} — Run an Xbox Series title natively on Windows",
        xiaohu_core::version::brand()
    )
}

#[cfg(feature = "mimalloc")]
mod mimalloc_stats {
    // Verified against bundled libmimalloc-sys-0.1.49 v3 (`mimalloc/v3/include/mimalloc-stats.h`,
    // `MI_STAT_VERSION == 5`).
    const MI_STAT_VERSION: usize = 5;
    const MI_BIN_HUGE: usize = 73;
    const MI_CBIN_COUNT: usize = 6;

    #[repr(transparent)]
    #[derive(Clone, Copy)]
    struct MiSubprocId(*mut std::ffi::c_void);

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct MiStatCount {
        total: i64,
        peak: i64,
        current: i64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct MiStatCounter {
        total: i64,
    }

    #[repr(C)]
    struct MiStats {
        size: usize,
        version: usize,
        pages: MiStatCount,
        reserved: MiStatCount,
        committed: MiStatCount,
        _rest_fields: [u8; 456],
        _stat_reserved: [MiStatCount; 4],
        _stat_counter_reserved: [MiStatCounter; 4],
        _malloc_bins: [MiStatCount; MI_BIN_HUGE + 1],
        _page_bins: [MiStatCount; MI_BIN_HUGE + 1],
        _chunk_bins: [MiStatCount; MI_CBIN_COUNT],
    }

    #[cfg(target_pointer_width = "64")]
    const _: () = {
        assert!(size_of::<MiStats>() == 4368);
        assert!(std::mem::offset_of!(MiStats, reserved) == 40);
        assert!(std::mem::offset_of!(MiStats, committed) == 64);
    };

    unsafe extern "C" {
        fn mi_subproc_main() -> MiSubprocId;
        fn mi_subproc_stats_get_exclusive(subproc_id: MiSubprocId, stats: *mut MiStats) -> bool;
    }

    pub(super) fn commit() -> Option<xiaohu_gpu::AllocatorCommit> {
        // SAFETY: `MiStats` is plain POD data where all-zero is valid; `size` and
        // `version` are set before calling mimalloc, which validates both.
        let mut stats: MiStats = unsafe { std::mem::zeroed() };
        stats.size = size_of::<MiStats>();
        stats.version = MI_STAT_VERSION;
        // SAFETY: `mi_subproc_main()` returns the main subprocess id and `stats` is
        // a writable, properly sized `MiStats` on this stack.
        let ok = unsafe { mi_subproc_stats_get_exclusive(mi_subproc_main(), &mut stats) };
        if !ok {
            return None;
        }
        Some(xiaohu_gpu::AllocatorCommit {
            committed: stats.committed.current.max(0) as u64,
            reserved: stats.reserved.current.max(0) as u64,
        })
    }

    #[cfg(test)]
    #[test]
    fn mimalloc_commit_reports_committed_and_reserved_bytes() {
        let before = commit().expect("mi_subproc_stats_get_exclusive accepts MiStats v5");
        let buf = vec![0x5Au8; 16 << 20];
        std::hint::black_box(&buf);
        let during = commit().expect("mimalloc stats stay readable");
        assert!(during.committed >= before.committed, "{before:?} -> {during:?}");
        assert!(during.committed >= 16 << 20, "{during:?}");
        assert!(during.reserved >= during.committed, "{during:?}");
        drop(buf);
    }
}

/// Reads mimalloc's subprocess-level committed and reserved bytes with a single
/// lock-free copy (`mi_subproc_stats_get_exclusive`, ~1 us, no heap walk).
pub(crate) fn mimalloc_commit() -> Option<xiaohu_gpu::AllocatorCommit> {
    #[cfg(feature = "mimalloc")]
    {
        mimalloc_stats::commit()
    }
    #[cfg(not(feature = "mimalloc"))]
    {
        None
    }
}
#[derive(Parser)]
#[command(
    name = "xiaohu",
    version = xiaohu_core::VERSION,
    about = cli_about()
)]
struct Cli {
    /// Display language (e.g. en, de, fr, es, pl, pt-BR, ru, tr, zh-CN, zh-TW, auto).
    #[arg(long, global = true, value_name = "TAG")]
    lang: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Summarise one PE image: headers, sections, imports, TLS, build id.
    Inspect {
        file: PathBuf,
        /// List every imported function.
        #[arg(long)]
        imports: bool,
        /// List every exported function.
        #[arg(long)]
        exports: bool,
    },
    /// Aggregate the imports of every PE image under the given paths and
    /// show which ones our runtime covers. Defaults to the game directory
    /// (`XIAOHU_GAME_DIR` / `VICTORY_GAME_DIR`).
    Census {
        paths: Vec<PathBuf>,
        /// Do not count host pass-through as covered.
        #[arg(long)]
        strict: bool,
        /// List every missing `dll!function`, most used first.
        #[arg(long)]
        missing: bool,
    },
    /// List the `dll!export` pairs an import library describes.
    LibExports {
        lib: PathBuf,
        /// List every export, not just per-DLL counts.
        #[arg(long)]
        list: bool,
    },
    /// Find shader containers in files or directories (also inside engine
    /// archives, if uncompressed) and report their layout.
    ShaderInfo {
        paths: Vec<PathBuf>,
        /// Print one line per container found.
        #[arg(long)]
        verbose: bool,
        /// Also list the decoded native instructions (implies --verbose).
        #[arg(long)]
        disasm: bool,
    },
    /// Run every shader found (containers, SGD5 files) through the
    /// translator and report what it cannot handle yet.
    Translate {
        paths: Vec<PathBuf>,
        /// Check emitted DXIL with dxil.dll's validator (`XIAOHU_DXIL`,
        /// else the newest Windows SDK's).
        #[arg(long)]
        validate: bool,
        /// Also create a host D3D12 pipeline for each emitted shader.
        #[arg(long)]
        pipelines: bool,
        /// Print one line per program and outcome.
        #[arg(long)]
        list: bool,
        /// Worker threads (default: every logical core).
        #[arg(long)]
        jobs: Option<std::num::NonZeroUsize>,
    },
    /// Compile and cache missing D3D12 host pipelines from earlier runs
    /// (`created-pipelines.bin`) without starting the title.
    Preload {
        /// Optional game folder path (accepted for launcher compatibility).
        game_dir: Option<PathBuf>,
        /// Worker threads (default: logical cores minus 1-2 on >=24 GB hosts, or `XIAOHU_PIPELINE_WORKERS`).
        #[arg(long)]
        jobs: Option<usize>,
        /// Re-verify and rebuild cached pipeline blobs (e.g. after a GPU driver update).
        #[arg(long)]
        again: bool,
        /// Preload only Tier-1 + common gameplay pipelines (compute, early gameplay, common list, quad variants, bake).
        #[arg(long)]
        used: bool,
        /// Preload all recorded pipelines (~84k), overriding `--used` and `VICTORY_PRELOAD_USED=1`.
        #[arg(long)]
        all: bool,
        /// Accepted for v2.3 launcher compatibility.
        #[arg(long)]
        auto: bool,
        /// Optional cancel signal file: if created on disk, stop cleanly and flush built blobs.
        #[arg(long = "cancel-file", value_name = "FILE")]
        cancel_file: Option<PathBuf>,
    },
    /// Regenerate a clean `common-pipelines.txt` (card- and driver-independent)
    /// from one or more cache folders.
    ExportCommon {
        /// Cache folder(s) containing `pipelines/drawn-pipelines.txt` etc. (repeatable; defaults to active cache).
        #[arg(long = "cache", value_name = "DIR")]
        caches: Vec<PathBuf>,
        /// Optional existing key list file(s) to merge into the output (repeatable).
        #[arg(long = "include", value_name = "FILE")]
        includes: Vec<PathBuf>,
        /// Destination file path (e.g. `shaders/common-pipelines.txt`).
        #[arg(long = "out", value_name = "FILE")]
        out: PathBuf,
    },
    /// Build a chronological shipped `first-use-pipelines.txt` manifest from one or
    /// more session cache folders (`drawn-pipelines.txt`, `dispatched-pipelines.txt`,
    /// `quad-pipelines.txt`) preserving exact first-use order.
    ExportFirstUse {
        /// Cache folder(s) containing `pipelines/drawn-pipelines.txt` etc. (repeatable; defaults to active cache).
        #[arg(long = "cache", value_name = "DIR")]
        caches: Vec<PathBuf>,
        /// Optional existing first-use manifest file(s) to seed ahead of caches (repeatable).
        #[arg(long = "include", value_name = "FILE")]
        includes: Vec<PathBuf>,
        /// Destination file path (e.g. `shaders/first-use-pipelines.txt`).
        #[arg(long = "out", value_name = "FILE")]
        out: PathBuf,
    },
    /// Build a compact `archive-pipelines.bin` (`XHARC001`) recipe table from
    /// one or more session cache folders (`created-pipelines.bin`) for
    /// archive-backed precompilation (`XIAOHU_ARCHIVE_PRECOMPILE`).
    ExportArchiveRecipes {
        /// Cache folder(s) containing `pipelines/created-pipelines.bin` (repeatable; defaults to active cache).
        #[arg(long = "cache", value_name = "DIR")]
        caches: Vec<PathBuf>,
        /// Destination file path (e.g. `shaders/archive-pipelines.bin`).
        #[arg(long = "out", value_name = "FILE")]
        out: PathBuf,
    },
    /// Print the deterministic 64-hex shader cache key (and optional v3 cache probe)
    /// for the launcher's Preload Shaders status badge.
    ShaderKey {
        /// Path to `victory-settings.txt`.
        #[arg(long, value_name = "FILE")]
        settings: Option<PathBuf>,
        /// Also inspect `<cache>\pipelines` for existing v3 cached blobs.
        #[arg(long = "probe-cache")]
        probe_cache: bool,
    },
    /// Generate, merge, or inspect verified `XSD1` per-program shader
    /// output-digest manifests for `XIAOHU_SHADER_DIGEST_KEEP=1`.
    ShaderDigestManifest {
        /// Path to `created-shaders.bin` (defaults to `<cache>\pipelines\created-shaders.bin`).
        #[arg(long, value_name = "FILE")]
        shaders: Option<PathBuf>,
        /// Destination manifest file path (e.g. `shader-digests.bin`).
        #[arg(long = "out", value_name = "FILE")]
        out: Option<PathBuf>,
        /// Also include quad-masked pixel shader output digests.
        #[arg(long)]
        quad: bool,
        /// Worker threads (default: logical cores).
        #[arg(long)]
        jobs: Option<usize>,
        /// Prior release 64-hex `shader_cache::sources_digest()` hash(es) for O(1) v2 -> v3 promotion.
        #[arg(long = "prev-sources", value_name = "HEX64")]
        prev_sources: Vec<String>,
        /// Merge multiple single-profile `XSD1` manifests from the same build into `--out`.
        #[arg(long = "merge", value_name = "FILE")]
        merge: Vec<PathBuf>,
        /// Print this build's 64-hex `shader_cache::sources_digest()` and exit.
        #[arg(long = "print-sources-digest")]
        print_sources_digest: bool,
        /// Print the 64-hex `shader_cache::sources_digest()` of the release whose folder this is and exit.
        #[arg(long = "sources-digest-of", value_name = "FOLDER")]
        sources_digest_of: Option<PathBuf>,
        /// Make the list as a PC with this card would: nvidia, nvidia-gtx10, amd, amd-rdna4 or amd-rdna1
        /// (default: this PC's card).
        #[arg(long, value_name = "CARD")]
        card: Option<String>,
        /// With --card nvidia: a card that holds the wide (2M) view heap.
        #[arg(long = "wide-heap")]
        wide_heap: bool,
    },
    /// Prepare, map and bind a title executable; with --execute, run it.
    Run {
        exe: PathBuf,
        /// What unimplemented imports do when called.
        #[arg(long, value_enum, default_value_t = Unimplemented::Trap)]
        unimplemented: Unimplemented,
        /// Disable host pass-through (everything must be implemented by us).
        #[arg(long)]
        strict: bool,
        /// Actually start the title. Without it, stop after binding.
        #[arg(long)]
        execute: bool,
        /// The console model the title sees (device type, memory).
        #[arg(long, value_enum, default_value_t = Console::SeriesX)]
        console: Console,
        /// The title's budget for streamed memory (texture levels and
        /// geometry) in MB, in place of the one it sets for the console it
        /// sees: for a card with less memory than that console. Lower
        /// only; the title drops levels to fit.
        #[arg(long, value_name = "MB", value_parser = parse_budget_mb)]
        stream_budget: Option<u64>,
        /// The budget of the card's memory the layer goes by, in MB, in
        /// place of the system's where it is lower: for a card other
        /// programs share, or to run as a smaller card.
        #[arg(long, value_name = "MB", value_parser = parse_budget_mb)]
        card_budget: Option<u64>,
        /// Enable safe 16 GB RAM defaults regardless of detected physical RAM
        /// (enabled automatically when physical RAM is below 20 GB).
        #[arg(long = "ram-16gb")]
        ram_16gb: bool,
        /// Disable automatic 16 GB RAM safe defaults (overrides --ram-16gb).
        #[arg(long = "no-ram-16gb")]
        no_ram_16gb: bool,
        /// Enable safe 8 GB VRAM defaults regardless of detected GPU VRAM
        /// (enabled automatically when GPU VRAM is below 8.5 GB).
        #[arg(long = "card-8gb")]
        card_8gb: bool,
        /// Disable automatic 8 GB / 10 GB VRAM safe defaults (overrides --card-8gb).
        #[arg(long = "no-card-8gb")]
        no_card_8gb: bool,
        /// Force the 12 GB Series X VRAM profile on regardless of budget.
        #[arg(long = "card-12gb")]
        card_12gb: bool,
        /// Disable the automatic 12 GB Series X VRAM profile (overrides --card-12gb).
        #[arg(long = "no-card-12gb")]
        no_card_12gb: bool,
        /// Skip the launcher-token check and start the title directly (advanced / tooling).
        #[arg(long)]
        direct: bool,
        /// Arguments for the title, after `--` (it reads the whole command
        /// line; a title that relaunches itself passes some).
        #[arg(last = true)]
        title_args: Vec<String>,
    },
    /// Launch a title directly with Xiaohu defaults (compatible with
    /// Xiaohu v2.3 launcher invocations and `victory-settings.txt`).
    Play {
        /// Path to the title executable or game folder (defaults to
        /// `game_scarlett_master.exe` beside `xiaohu.exe`, in
        /// `XIAOHU_GAME_DIR`/`VICTORY_GAME_DIR`, or in the current directory).
        exe: Option<PathBuf>,
        /// Console profile (`series-x` or `series-s`).
        #[arg(long, value_enum)]
        console: Option<Console>,
        /// Shorthand for `--console series-s`.
        #[arg(long = "series-s")]
        series_s: bool,
        /// Upscaler / DLSS mode (`dlaa`/`native`, `ultraquality`, `quality`,
        /// `balanced`, `performance`, `ultraperformance`, `off`, `fsr`).
        #[arg(long, value_name = "MODE")]
        dlss: Option<String>,
        /// Frame generation multiplier (`0`, `2`, `3`, `4`, `5`, `6`).
        #[arg(long, value_name = "N")]
        framegen: Option<u32>,
        /// Frame generator backend (`auto`, `dlss`, `fsr`, `fsr4`, `mvfg`, `vfg`).
        #[arg(long = "fg-type", value_name = "TYPE")]
        fg_type: Option<String>,
        /// Frame-rate cap (e.g. `30`, `40`, `60`, `120`; `1000` = uncapped).
        #[arg(long, value_name = "FPS")]
        fps: Option<u32>,
        /// Set an environment toggle for this run (repeatable): `--set KEY=VALUE`.
        #[arg(long = "set", value_name = "NAME=VALUE")]
        set: Vec<String>,
        /// What unimplemented imports do when called.
        #[arg(long, value_enum, default_value_t = Unimplemented::Trap)]
        unimplemented: Unimplemented,
        /// Disable host pass-through (everything must be implemented by us).
        #[arg(long)]
        strict: bool,
        /// Title streamed-memory budget in MB.
        #[arg(long, value_name = "MB", value_parser = parse_budget_mb)]
        stream_budget: Option<u64>,
        /// Card memory budget in MB.
        #[arg(long, value_name = "MB", value_parser = parse_budget_mb)]
        card_budget: Option<u64>,
        /// Enable safe 16 GB RAM defaults regardless of detected physical RAM.
        #[arg(long = "ram-16gb")]
        ram_16gb: bool,
        /// Disable automatic 16 GB RAM safe defaults (overrides --ram-16gb).
        #[arg(long = "no-ram-16gb")]
        no_ram_16gb: bool,
        /// Enable safe 8 GB VRAM defaults regardless of detected GPU VRAM.
        #[arg(long = "card-8gb")]
        card_8gb: bool,
        /// Disable automatic 8 GB / 10 GB VRAM safe defaults (overrides --card-8gb).
        #[arg(long = "no-card-8gb")]
        no_card_8gb: bool,
        /// Force the 12 GB Series X VRAM profile on regardless of budget.
        #[arg(long = "card-12gb")]
        card_12gb: bool,
        /// Disable the automatic 12 GB Series X VRAM profile (overrides --card-12gb).
        #[arg(long = "no-card-12gb")]
        no_card_12gb: bool,
        /// Skip the launcher-token check and start the title directly (advanced / tooling).
        #[arg(long)]
        direct: bool,
        /// Arguments for the title, after `--`.
        #[arg(last = true)]
        title_args: Vec<String>,
    },
    /// Show Xiaohu paths (`VICTORY_HOME`, `XIAOHU_GAME_DIR`/`VICTORY_GAME_DIR`,
    /// `cache_dir`, `data_dir`, `logs_dir`), `victory-settings.txt` status, and
    /// detected hardware.
    Config,
    /// Print the F1 settings menu definition as JSON for the Xiaohu Launcher.
    SettingsSchema,
    /// Bundle the latest Xiaohu logs and settings into a ZIP. Review it for personal information before sharing.
    ZipLogs,
    /// Import Xbox game saves from another install folder or a `.zip` archive
    /// into Xiaohu's data directory (backing up existing saves and keeping game settings).
    ImportSave {
        /// Path to a save folder (install root, `data`, `<title_id>`, `saves`,
        /// `<XUID>`, `<SCID>`, or containers folder) or `.zip` file.
        path: PathBuf,
        /// Override Xiaohu's data directory (defaults to `config.data_dir`).
        #[arg(long = "data-dir", value_name = "DIR")]
        data_dir: Option<PathBuf>,
        /// Override the 8-hex Xbox title ID (defaults to `7952987A`).
        #[arg(long = "title-id", value_name = "ID", default_value = save_import::DEFAULT_TITLE_ID)]
        title_id: String,
    },
    /// List the playthroughs (groups of saves), make one, or choose the one the next start plays.
    /// Only while the game is not running; no save is moved or deleted.
    Playthrough {
        #[command(subcommand)]
        action: playthrough_cmd::Action,
        /// Override Xiaohu's data directory (defaults to `config.data_dir`).
        #[arg(long = "data-dir", value_name = "DIR", global = true)]
        data_dir: Option<PathBuf>,
    },
    /// Show or set Windows' GPU timeout (`TdrDelay`, `TdrDdiDelay`) so slow
    /// frames are not reset as a hung GPU. Setting needs Administrator and a
    /// restart of Windows.
    #[cfg(windows)]
    Tdr {
        /// Seconds the GPU may take before Windows resets it (5 to 60). Only
        /// raises: a value already at or above it is kept.
        #[arg(long, value_name = "SECONDS")]
        delay: Option<u32>,
        /// Delete both values, back to Windows' defaults.
        #[arg(long, conflicts_with = "delay")]
        reset: bool,
    },
    /// Inspect or configure NVIDIA's driver profile for xiaohu: shader heap
    /// (`0x001ABC0F`), isolated DXCache directory (`0x00199FFF`), and shader
    /// disk-cache size cap (`0x00AC8497`).
    #[cfg(windows)]
    NvProfile {
        /// Set the shader heap to 1024 or 2048 MiB (requires Administrator).
        #[arg(long, value_name = "MB")]
        mb: Option<u32>,
        /// Isolate NVIDIA's DXCache (`0x00199FFF`) into `<cache_dir>/nv-dxcache` (requires Administrator).
        #[arg(long, conflicts_with = "dxcache_dir")]
        isolate_dxcache: bool,
        /// Isolate NVIDIA's DXCache (`0x00199FFF`) into a specific local directory (requires Administrator).
        #[arg(long, value_name = "DIR", conflicts_with = "isolate_dxcache")]
        dxcache_dir: Option<PathBuf>,
        /// Set per-profile NVIDIA shader disk-cache cap (`0x00AC8497`): 4096..=1048576 MiB or `unlimited` (requires Administrator).
        #[arg(long, value_name = "MB|unlimited", value_parser = nvprofile::parse_dxcache_mb)]
        dxcache_mb: Option<u32>,
        /// Also apply settings to an existing non-Xiaohu NVIDIA profile if an executable already belongs to one.
        #[arg(long)]
        allow_existing_profile: bool,
        /// Remove the shader-heap driver profile (requires Administrator).
        #[arg(long, conflicts_with_all = ["mb", "isolate_dxcache", "dxcache_dir", "dxcache_mb", "allow_existing_profile", "exes"])]
        remove: bool,
        /// Extra executables to check by name or full path; write options install by basename.
        #[arg(long = "exe", value_name = "EXE")]
        exes: Vec<String>,
    },
    /// Replay a captured frame of compute dispatches offline on D3D12,
    /// verifying every UAV output bit-for-bit and timing each program.
    #[cfg(windows)]
    ReplayCompute {
        /// Capture folder created by `XIAOHU_REPLAY_CAPTURE=<folder>`.
        folder: PathBuf,
        /// Timed runs per dispatch for median GPU card time (default: 11).
        #[arg(long, default_value_t = 11, value_name = "N")]
        runs: u32,
        /// Set an environment switch before translating shaders (repeatable): `--set NAME=VALUE`.
        #[arg(long = "set", value_name = "NAME=VALUE")]
        set: Vec<String>,
        /// Force the WARP software D3D12 adapter (or set `XIAOHU_WARP=1`).
        #[arg(long)]
        warp: bool,
        /// Replay only compute programs whose 16-hex hash starts with this prefix.
        #[arg(long, value_name = "HASH")]
        filter: Option<String>,
        /// Skip `shader_replace` replacements and test pure translator output.
        #[arg(long = "no-replace")]
        no_replace: bool,
    },
}

impl Command {
    /// Returns `Some(direct)` if this subcommand starts the title (`run --execute`
    /// or `play`), or `None` for all non-game / dry-run subcommands.
    fn launch_gate_request(&self) -> Option<bool> {
        match self {
            Self::Run {
                execute: true,
                direct,
                ..
            }
            | Self::Play { direct, .. } => Some(*direct),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Unimplemented {
    Trap,
    Zero,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Console {
    SeriesX,
    SeriesS,
}

/// Summary of startup hardware auto-detection and any safe defaults applied.
pub struct HardwareSummary {
    pub info: HardwareInfo,
    pub ram_16gb_on: bool,
    pub ram_16gb_forced: bool,
    pub vram_tier: VramTier,
    pub card_8gb_forced: bool,
    pub card_6gb_profile: bool,
    pub applied_env: Vec<(String, String)>,
    /// Why a saved Frame Generation starts lower than it was saved, if it does.
    pub framegen_held: Option<String>,
}

/// Writes one line to `w`, silently ignoring I/O errors such as a closed
/// launcher stdout pipe (`ERROR_NO_DATA` / os error 232) so printing never
/// panics during startup, gameplay callbacks, or shutdown.
pub(crate) fn write_stdout_line(w: &mut impl std::io::Write, args: std::fmt::Arguments<'_>) {
    let _ = w.write_fmt(args);
    let _ = w.write_all(b"\n");
}

macro_rules! outln {
    ($($arg:tt)*) => {
        crate::write_stdout_line(&mut std::io::stdout(), format_args!($($arg)*))
    };
}
pub(crate) use outln;

impl HardwareSummary {
    pub fn print_lines(&self) {
        let ram = self
            .info
            .ram_mb
            .map_or_else(|| "unknown".to_owned(), |mb| format!("{mb} MB"));
        let gpu = match (&self.info.gpu_name, self.info.vram_mb) {
            (Some(name), Some(mb)) => format!("{name} ({mb} MB VRAM)"),
            (Some(name), None) => name.clone(),
            (None, Some(mb)) => format!("{mb} MB VRAM"),
            (None, None) => "unknown GPU".to_owned(),
        };
        outln!("hardware       RAM {ram}, {gpu}");
        if self.ram_16gb_on {
            let why = if self.ram_16gb_forced {
                "--ram-16gb"
            } else {
                "<20 GB RAM auto-detect; --no-ram-16gb to disable"
            };
            outln!("memory tier    16 GB RAM safe defaults active ({why})");
        }
        match self.vram_tier {
            VramTier::Card8Gb => {
                let why = if self.card_8gb_forced {
                    "--card-8gb"
                } else {
                    "<8.5 GB VRAM auto-detect; --no-card-8gb to disable"
                };
                outln!("vram tier      8 GB VRAM safe defaults active ({why})");
            }
            VramTier::Card10Gb => {
                outln!(
                    "vram tier      10 GB VRAM safe defaults active (auto-detect; --no-card-8gb to disable)"
                );
            }
            VramTier::Standard => {}
        }
        if self.card_6gb_profile {
            outln!("vram profile   6 GB card profile active (opt-in XIAOHU_CARD6_PROFILE=1)");
        }
        if !self.applied_env.is_empty() {
            let summary = self
                .applied_env
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(", ");
            outln!("safe defaults  {summary}");
        }
        if let Some(why) = &self.framegen_held {
            outln!("frame gen      {why}");
        }
    }
}

/// Default `--stream-budget` (MB) for 6 GB GPUs (`<= 6500 MB` VRAM). It was 1500 until v3.1.2: below
/// what the title keeps loaded and cannot unload (about 2.1 to 2.2 GB in the Series S modes), so its
/// streaming pool sat full from the start and the title stopped itself at its first blocking load
/// (the breakpoint at image+0x2279daa, reported from two 6 GB laptop cards).
const STREAM_BUDGET_6GB_MB: &str = "2500";
/// Safe default `--stream-budget` (MB) for 8 GB GPUs (`VramTier::Card8Gb`).
const STREAM_BUDGET_8GB_MB: &str = "2500";
/// Upper VRAM bound (inclusive, in MiB) for classifying a 6 GB GPU.
const VRAM_6GB_MAX_MB: u64 = 6_500;

/// The storage readers' staging size for small PCs, where nobody chose one. A
/// size set in the environment counts as a person's and is kept whatever the
/// memory; this one is ours, so it may shrink while memory is short.
fn staging_default(current_env: &BTreeMap<String, String>, out: &mut Vec<(String, String)>) {
    const SIZE: &str = "XIAOHU_DSTORAGE_STAGING_MB";
    const YIELDS: &str = "XIAOHU_DSTORAGE_STAGING_YIELDS";
    let set = |k: &str| current_env.get(k).is_some_and(|v| !v.is_empty());
    if set(SIZE) || out.iter().any(|(k, _)| k == SIZE) {
        return;
    }
    out.push((SIZE.to_owned(), "64".to_owned()));
    if !set(YIELDS) && !set("VICTORY_DSTORAGE_STAGING_YIELDS") {
        out.push((YIELDS.to_owned(), "1".to_owned()));
    }
}

/// Computes safe low-RAM / low-VRAM env defaults without ever overriding
/// user-set env vars or disturbing 32 GB / 10+ GB / 12+ GB PCs.
fn compute_hardware_safe_env(
    ram_16gb: bool,
    vram_tier: VramTier,
    vram_mb: Option<u64>,
    logical_cores: usize,
    current_env: &BTreeMap<String, String>,
    explicit_process_env: &BTreeSet<String>,
) -> Vec<(String, String)> {
    let card6_profile = advisor::card6_profile_from_map(current_env);
    if !ram_16gb && vram_tier == VramTier::Standard && !card6_profile {
        return Vec::new();
    }

    let mut out: Vec<(String, String)> = Vec::new();
    let is_unset = |k: &str, out: &[(String, String)]| {
        !current_env.get(k).is_some_and(|v| !v.is_empty()) && !out.iter().any(|(ok, _)| ok == k)
    };

    if card6_profile {
        if is_unset("XIAOHU_CONSOLE", &out) && is_unset("VICTORY_CONSOLE", &out) {
            out.push(("XIAOHU_CONSOLE".to_owned(), "series-s".to_owned()));
        }
        if is_unset("XIAOHU_HW_RT", &out) && is_unset("VICTORY_HW_RT", &out) {
            out.push(("XIAOHU_HW_RT".to_owned(), "0".to_owned()));
        }
        if is_unset("XIAOHU_FRAME_GENERATION", &out)
            && is_unset("VICTORY_FRAME_GENERATION", &out)
            && is_unset("VICTORY_MENU_FRAMEGEN", &out)
            && is_unset("VICTORY_FRAMEGEN", &out)
        {
            out.push(("XIAOHU_FRAME_GENERATION".to_owned(), "off".to_owned()));
        }
        if is_unset("XIAOHU_TEXTURE_DETAIL", &out) && is_unset("VICTORY_TEXTURE_DETAIL", &out) {
            out.push(("XIAOHU_TEXTURE_DETAIL".to_owned(), "1".to_owned()));
        }
        if is_unset("XIAOHU_STREAM_BUDGET", &out)
            && is_unset("VICTORY_STREAM_BUDGET", &out)
            && !explicit_process_env.contains("XIAOHU_STREAM_BUDGET")
            && !explicit_process_env.contains("VICTORY_STREAM_BUDGET")
        {
            out.push((
                "XIAOHU_STREAM_BUDGET".to_owned(),
                STREAM_BUDGET_6GB_MB.to_owned(),
            ));
        }
        if is_unset("XIAOHU_UPSCALER_SCALE", &out)
            && is_unset("VICTORY_UPSCALER_SCALE", &out)
            && is_unset("VICTORY_MENU_DLSS", &out)
        {
            out.push(("XIAOHU_UPSCALER_SCALE".to_owned(), "0.5".to_owned()));
        }
        // A 6 GB card is past its target all the time in the world. Depth twins
        // no pass uses are then paid for in the PC's memory, and without the
        // bound every unused texture goes at once, though its heap stays.
        if is_unset("XIAOHU_LAZY_DEPTH_TWINS", &out) && is_unset("VICTORY_LAZY_DEPTH_TWINS", &out) {
            out.push(("XIAOHU_LAZY_DEPTH_TWINS".to_owned(), "1".to_owned()));
        }
        if is_unset("XIAOHU_KEPT_TRIM_BOUND", &out) {
            out.push(("XIAOHU_KEPT_TRIM_BOUND".to_owned(), "1".to_owned()));
        }
        staging_default(current_env, &mut out);
    }

    if ram_16gb {
        staging_default(current_env, &mut out);
        if is_unset("XIAOHU_PRELOAD_THREADS", &out) && is_unset("XIAOHU_PRELOAD_CPU", &out) {
            out.push(("XIAOHU_PRELOAD_THREADS".to_owned(), "6".to_owned()));
        }
        // Six storage readers, not the four `dstorage.rs` would take by itself at 16 GB: a reader
        // waits for the drive nearly nine tenths of a request, so four read a third less at a time
        // (22 Dec 2026: 185 against 269 MB/s of 32 KiB reads from an NVMe drive), and these PCs load
        // slowest as it is. What two more hold is 16 MB of buffers at most. A count the player named
        // under any of the names `dstorage.rs` reads stays: ours would win over the older two.
        if logical_cores > 6
            && ["XIAOHU_DSTORAGE_WORKERS", "VICTORY_DSTORAGE_WORKERS", "DARNER_DSTORAGE_WORKERS"]
                .iter()
                .all(|&k| is_unset(k, &out))
        {
            out.push(("XIAOHU_DSTORAGE_WORKERS".to_owned(), "6".to_owned()));
        }
        // Pipeline RAM hybrid (owner, 9 Dec 2026: lazy compute off after the 16 GB tester): never evicts a
        // drawn pipeline (no LRU cap); shares identical live pipelines and stops ahead-of-use retention when
        // free RAM runs low. Lazy compute (XIAOHU_LAZY_COMPUTE_PIPELINES) and the LRU cap stay hand-set switches.
        for (k, alias) in [
            ("XIAOHU_PIPELINE_DEDUP", "VICTORY_PIPELINE_DEDUP"),
            ("XIAOHU_PIPELINE_RAM_GUARD", "VICTORY_PIPELINE_RAM_GUARD"),
        ] {
            if is_unset(k, &out) && is_unset(alias, &out) {
                out.push((k.to_owned(), "1".to_owned()));
            }
        }
    }

    match vram_tier {
        VramTier::Card8Gb => {
            staging_default(current_env, &mut out);
            // Safe default `--stream-budget` for 6-8 GB cards unless explicitly set via
            // process env, `victory-settings.txt`, or CLI `--stream-budget`.
            // 10 GB and 12+ GB cards stay completely untouched.
            let stream_budget_unset = is_unset("XIAOHU_STREAM_BUDGET", &out)
                && is_unset("VICTORY_STREAM_BUDGET", &out)
                && !explicit_process_env.contains("XIAOHU_STREAM_BUDGET")
                && !explicit_process_env.contains("VICTORY_STREAM_BUDGET");
            if stream_budget_unset {
                let budget_mb = match vram_mb {
                    Some(mb) if (1024..=VRAM_6GB_MAX_MB).contains(&mb) => STREAM_BUDGET_6GB_MB,
                    _ => STREAM_BUDGET_8GB_MB,
                };
                out.push(("XIAOHU_STREAM_BUDGET".to_owned(), budget_mb.to_owned()));
            }
        }
        VramTier::Card10Gb => {
            staging_default(current_env, &mut out);
        }
        VramTier::Standard => {}
    }

    out
}

/// Resolves the effective `--stream-budget` (in MB): an explicit CLI flag wins,
/// otherwise honors `XIAOHU_STREAM_BUDGET` or `VICTORY_STREAM_BUDGET` (including
/// automatic 6-8 GB safe defaults). Values of `0`, `off`, or `default` explicitly
/// keep the title's built-in stream budget.
fn resolve_stream_budget(cli_mb: Option<u64>) -> Option<u64> {
    if cli_mb.is_some() {
        return cli_mb;
    }
    resolve_stream_budget_from_env(|k| std::env::var(k).ok())
}

fn resolve_stream_budget_from_env(env: impl Fn(&str) -> Option<String>) -> Option<u64> {
    let raw = env("XIAOHU_STREAM_BUDGET")
        .filter(|v| !v.trim().is_empty())
        .or_else(|| env("VICTORY_STREAM_BUDGET").filter(|v| !v.trim().is_empty()))?;
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("default")
        || trimmed == "0"
    {
        return None;
    }
    parse_budget_mb(trimmed).ok()
}

/// Resolves the effective `--card-budget` (in MB): an explicit CLI flag wins,
/// otherwise honors `XIAOHU_CARD_BUDGET` or `VICTORY_CARD_BUDGET`. Values of
/// `0`, `off`, or `default` leave the system's DXGI budget uncapped.
fn resolve_card_budget(cli_mb: Option<u64>) -> Option<u64> {
    if cli_mb.is_some() {
        return cli_mb;
    }
    resolve_card_budget_from_env(|k| std::env::var(k).ok())
}

fn resolve_card_budget_from_env(env: impl Fn(&str) -> Option<String>) -> Option<u64> {
    let raw = env("XIAOHU_CARD_BUDGET")
        .filter(|v| !v.trim().is_empty())
        .or_else(|| env("VICTORY_CARD_BUDGET").filter(|v| !v.trim().is_empty()))?;
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("default")
        || trimmed == "0"
    {
        return None;
    }
    parse_budget_mb(trimmed).ok()
}

/// Resolves the console model for `xiaohu run`: honors an explicit
/// `XIAOHU_CONSOLE` / `VICTORY_CONSOLE` override (`series-x` or `series-s`),
/// otherwise keeps the CLI `--console` argument unchanged.
fn resolve_run_console(cli_console: Console) -> Console {
    resolve_run_console_from_env(cli_console, |k| std::env::var(k).ok())
}

fn resolve_run_console_from_env(
    cli_console: Console,
    env: impl Fn(&str) -> Option<String>,
) -> Console {
    let raw = env("XIAOHU_CONSOLE")
        .filter(|v| !v.trim().is_empty())
        .or_else(|| env("VICTORY_CONSOLE").filter(|v| !v.trim().is_empty()));
    match raw.as_deref().map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("series-x") => Console::SeriesX,
        Some(v) if v.eq_ignore_ascii_case("series-s") => Console::SeriesS,
        _ => cli_console,
    }
}
/// Applies `play` CLI flag overrides to process env before logging/threads start.
///
/// # Safety
/// Must be called on the main thread before spawning worker threads.
unsafe fn apply_play_cli_overrides(
    dlss: Option<&str>,
    framegen: Option<u32>,
    fg_type: Option<&str>,
    fps: Option<u32>,
    sets: &[String],
) -> Result<()> {
    let set_var = |k: &str, v: &str| {
        // SAFETY: caller guarantees single-threaded startup before threads exist.
        unsafe { std::env::set_var(k, v) };
    };

    if let Some(mode) = dlss {
        match mode.trim().to_ascii_lowercase().as_str() {
            "off" | "0" => set_var("XIAOHU_UPSCALER", "off"),
            "fsr" => set_var("XIAOHU_UPSCALER", "fsr"),
            "ultraquality" | "ultra_quality" | "ultra quality" | "ultra-quality" => {
                set_var("XIAOHU_UPSCALER", "dlss");
                set_var("XIAOHU_UPSCALER_SCALE", "0.77");
            }
            "quality" => {
                set_var("XIAOHU_UPSCALER", "dlss");
                set_var("XIAOHU_UPSCALER_SCALE", "0.6667");
            }
            "balanced" => {
                set_var("XIAOHU_UPSCALER", "dlss");
                set_var("XIAOHU_UPSCALER_SCALE", "0.58");
            }
            "performance" => {
                set_var("XIAOHU_UPSCALER", "dlss");
                set_var("XIAOHU_UPSCALER_SCALE", "0.5");
            }
            "ultraperformance" | "ultra_performance" | "ultra performance" | "ultra-performance" => {
                set_var("XIAOHU_UPSCALER", "dlss");
                set_var("XIAOHU_UPSCALER_SCALE", "0.3333");
            }
            "dlaa" | "native" => {
                set_var("XIAOHU_UPSCALER", "dlss");
                set_var("XIAOHU_UPSCALER_SCALE", "1.0");
            }
            other => anyhow::bail!(
                "unknown --dlss mode {other:?} (expected dlaa, ultraquality, quality, balanced, performance, ultraperformance, fsr, or off)"
            ),
        }
    }

    if let Some(fg) = framegen {
        match fg {
            0 => set_var("XIAOHU_FRAME_GENERATION", "off"),
            1 | 2 => set_var("XIAOHU_FRAME_GENERATION", "2x"),
            3 => set_var("XIAOHU_FRAME_GENERATION", "3x"),
            4 => set_var("XIAOHU_FRAME_GENERATION", "4x"),
            5 => set_var("XIAOHU_FRAME_GENERATION", "5x"),
            6 => set_var("XIAOHU_FRAME_GENERATION", "6x"),
            other => anyhow::bail!("unsupported --framegen value {other} (expected 0 or 2..=6)"),
        }
    }

    if let Some(kind) = fg_type {
        match kind.trim().to_ascii_lowercase().as_str() {
            "auto" => {}
            "dlss" => set_var("XIAOHU_FRAME_GENERATOR", "dlss"),
            "fsr" | "fsr3" | "fsr4" => set_var("XIAOHU_FRAME_GENERATOR", "fsr"),
            "mvfg" | "vfg" => set_var("XIAOHU_FRAME_GENERATOR", "mvfg"),
            other => anyhow::bail!(
                "unknown --fg-type {other:?} (expected auto, dlss, fsr, fsr4, mvfg, or vfg)"
            ),
        }
    }

    if let Some(cap) = fps {
        if (1..10).contains(&cap) {
            anyhow::bail!(
                "refusing absurdly low --fps cap {cap} (< 10 fps); use 10..=999 or 1000 for uncapped"
            );
        }
        if (10..1000).contains(&cap) {
            set_var("XIAOHU_FRAME_RATE", &cap.to_string());
        } else if cap == 1000 {
            set_var("XIAOHU_FRAME_RATE", "uncapped");
        }
    }

    let mut set_now = Vec::new();
    if framegen.is_some() {
        // Like --set, --framegen supersedes even a file setting of the same value.
        set_now.push("XIAOHU_FRAME_GENERATION".to_owned());
    }
    for entry in sets {
        let (k, v) = entry
            .split_once('=')
            .with_context(|| format!("--set expects NAME=VALUE, got {entry:?}"))?;
        let key = k.trim();
        anyhow::ensure!(!key.is_empty(), "--set key must not be empty");
        let val = v.trim();
        if val.is_empty() {
            // SAFETY: caller guarantees single-threaded startup before threads exist.
            unsafe { std::env::remove_var(key) };
        } else {
            set_var(key, val);
        }
        set_now.push(key.to_owned());
    }

    // Re-run VICTORY_* -> XIAOHU_* aliasing for any `--set VICTORY_...=...` flags.
    // SAFETY: single-threaded startup before worker threads exist.
    unsafe { xiaohu_core::config::apply_victory_env_aliases(&set_now) };
    Ok(())
}

/// Resolves the console profile for `xiaohu play`: explicit CLI flags win over
/// `VICTORY_MENU_CONSOLE=series-s`, defaulting to `Console::SeriesX`.
fn resolve_play_console(cli_console: Option<Console>, series_s: bool) -> Console {
    if series_s {
        return Console::SeriesS;
    }
    if let Some(c) = cli_console {
        return c;
    }
    if std::env::var("VICTORY_MENU_CONSOLE")
        .is_ok_and(|v| v.trim().eq_ignore_ascii_case("series-s"))
    {
        return Console::SeriesS;
    }
    Console::SeriesX
}

/// Locates the title executable for `xiaohu play`.
fn resolve_play_exe(explicit: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        if path.is_dir() {
            let candidate = path.join(DEFAULT_GAME_EXE);
            anyhow::ensure!(
                candidate.is_file(),
                "{} not found inside {}",
                DEFAULT_GAME_EXE,
                path.display()
            );
            return Ok(candidate);
        }
        return Ok(path);
    }

    let mut search_dirs: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        search_dirs.push(dir.to_path_buf());
        if let Some(parent) = dir.parent() {
            search_dirs.push(parent.to_path_buf());
        }
    }
    if let Ok(cfg) = xiaohu_core::Config::load()
        && let Some(game) = cfg.game_dir
    {
        search_dirs.push(game);
    }
    if let Ok(cwd) = std::env::current_dir() {
        search_dirs.push(cwd);
    }

    for dir in &search_dirs {
        let candidate = dir.join(DEFAULT_GAME_EXE);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }

    anyhow::bail!(
        "could not find {DEFAULT_GAME_EXE} beside xiaohu.exe, in XIAOHU_GAME_DIR/VICTORY_GAME_DIR, \
         or in the current directory; pass the path explicitly: xiaohu play <path\\to\\{DEFAULT_GAME_EXE}>"
    )
}

fn explicit_profile_keys(process: &BTreeSet<String>, stream_budget: Option<u64>) -> BTreeSet<String> {
    let mut keys = process.clone();
    if stream_budget.is_some() {
        keys.insert("XIAOHU_STREAM_BUDGET".to_owned());
    }
    // The process snapshot predates both alias mapping and command-line overrides.
    if xiaohu_core::config::env_source("XIAOHU_FRAME_GENERATION")
        == xiaohu_core::config::EnvSource::EnvOrLauncher
    {
        keys.insert("XIAOHU_FRAME_GENERATION".to_owned());
    }
    keys
}

/// Detects hardware and applies `<20 GB` RAM / `<8.5 GB` & `10 GB` VRAM safe
/// defaults at single-threaded startup before logging or worker threads start.
///
/// # Safety
/// Must be called on the main thread before spawning worker threads.
unsafe fn prepare_hardware_profile(
    ram_16gb: bool,
    no_ram_16gb: bool,
    card_8gb: bool,
    no_card_8gb: bool,
    cli_stream_budget: Option<u64>,
    explicit_process_env: &BTreeSet<String>,
) -> HardwareSummary {
    let info = advisor::detect_hardware();
    let ram_16gb_on = advisor::ram_16gb_active(ram_16gb, no_ram_16gb, info.ram_mb);
    let vram_tier = advisor::vram_tier(card_8gb, no_card_8gb, info.vram_mb);
    let logical_cores = xiaohu_core::sim_pc::logical_processors(4);
    let current_env: BTreeMap<String, String> = std::env::vars().collect();

    let explicit_keys = explicit_profile_keys(explicit_process_env, cli_stream_budget);

    let mut applied_env = compute_hardware_safe_env(
        ram_16gb_on,
        vram_tier,
        info.vram_mb,
        logical_cores,
        &current_env,
        &explicit_keys,
    );
    let own_mb = match info.vram_mb.unwrap_or(0) {
        _ if no_card_8gb => 0,
        mb if card_8gb => mb.clamp(1, 8_703),
        mb => mb,
    };
    let framegen_held =
        saved_framegen::hold_here(&current_env, &explicit_keys, info.gpu_name.as_deref(), own_mb).map(|(count, told)| {
            applied_env.push(("XIAOHU_FRAME_GENERATION".to_owned(), count));
            told
        });
    for (k, v) in &applied_env {
        // SAFETY: caller guarantees single-threaded startup before threads exist.
        unsafe { std::env::set_var(k, v) };
    }
    if !applied_env.is_empty() {
        xiaohu_core::config::record_profile_env_keys(
            applied_env.iter().map(|(k, _)| k.clone()),
        );
    }

    let card_6gb_profile = advisor::card6_profile_from_map(&current_env);
    HardwareSummary {
        info,
        ram_16gb_on,
        ram_16gb_forced: ram_16gb && !no_ram_16gb,
        vram_tier,
        card_8gb_forced: card_8gb && !no_card_8gb,
        card_6gb_profile,
        applied_env,
        framegen_held,
    }
}

/// Whether a variable, or `victory-settings.txt` through one, asks for ray tracing.
fn ray_tracing_asked(xiaohu: Option<&str>, victory: Option<&str>) -> bool {
    use xiaohu_gpu::hwrt_policy::parse_explicit_choice;
    parse_explicit_choice(xiaohu).or_else(|| parse_explicit_choice(victory)) == Some(true)
}

/// Turns ray tracing off (`XIAOHU_HW_RT=0`) where it is asked for on a card that cannot do it
/// ([`xiaohu_gpu::gtx::rays_stay_off`]), before anything reads it: the shaders, their cache and
/// what stands in for the rays then all agree. The card's name if so. `hardware`: what this
/// start has read already.
///
/// # Safety
/// Must be called on the main thread before spawning worker threads.
unsafe fn keep_ray_tracing_off(hardware: Option<&HardwareSummary>) -> Option<String> {
    const SWITCH: &str = "XIAOHU_HW_RT";
    let set = |name: &str| std::env::var(name).ok();
    if !ray_tracing_asked(set(SWITCH).as_deref(), set("VICTORY_HW_RT").as_deref()) {
        return None;
    }
    let card = match hardware {
        Some(summary) => summary.info.gpu_name.clone(),
        None => xiaohu_gpu::dxgi::selected_card().map(|(name, _)| name),
    };
    let card = card.filter(|name| xiaohu_gpu::gtx::rays_stay_off(Some(name.as_str())))?;
    // SAFETY: caller guarantees single-threaded startup before threads exist.
    unsafe { std::env::set_var(SWITCH, "0") };
    xiaohu_core::config::record_profile_env_keys([SWITCH.to_owned()]);
    Some(card)
}

/// Prepares `%LOCALAPPDATA%\victory\logs\xiaohu-v3-<stamp>-<pid>.log` when
/// executing a title and no explicit log file env var was set.
///
/// # Safety
/// Must be called on the main thread before `xiaohu_core::logging::init()`.
unsafe fn prepare_run_log_env() -> Option<PathBuf> {
    let disabled = |k: &str| std::env::var(k).is_ok_and(|v| v.trim() == "1");
    if disabled("XIAOHU_NO_LOG_FILE") || disabled("VICTORY_NO_LOG_FILE") {
        return None;
    }
    if let Some(existing) = std::env::var_os("XIAOHU_LOG_FILE")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("VICTORY_LOG_FILE").filter(|v| !v.is_empty()))
    {
        return Some(PathBuf::from(existing));
    }
    let cfg = xiaohu_core::Config::load().ok()?;
    let log_path = xiaohu_core::logging::prepare_run_log(&cfg.logs_dir).ok()?;
    // Ours, not the player's: a restart from the menu must not write into this run's file.
    let mark = std::env::var(xiaohu_hle::settings::START_FILLED).ok();
    let mark = xiaohu_hle::settings::start_filled_with(mark.as_deref(), "XIAOHU_LOG_FILE");
    // SAFETY: single-threaded startup before logging or worker threads start.
    unsafe {
        std::env::set_var("XIAOHU_LOG_FILE", &log_path);
        std::env::set_var(xiaohu_hle::settings::START_FILLED, mark);
    }
    Some(log_path)
}

const MAX_BUDGET_MB: u64 = 1_048_576;

fn parse_budget_mb(value: &str) -> Result<u64, String> {
    let mb = value
        .parse::<u64>()
        .map_err(|_| format!("budget must be a positive integer in MB (1..={MAX_BUDGET_MB})"))?;
    if (1..=MAX_BUDGET_MB).contains(&mb) {
        Ok(mb)
    } else {
        Err(format!(
            "budget must be a positive integer in MB (1..={MAX_BUDGET_MB})"
        ))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RelaunchState {
    Ready,
    Unconfirmed { disabled_zone_trace: bool },
}

fn prepare_relaunch(
    is_run: bool,
    wait_previous: impl FnOnce() -> bool,
    disable_zone_trace: impl FnOnce() -> bool,
) -> RelaunchState {
    if !is_run || wait_previous() {
        return RelaunchState::Ready;
    }
    let disabled_zone_trace = disable_zone_trace();
    RelaunchState::Unconfirmed {
        disabled_zone_trace,
    }
}

fn main() -> Result<()> {
    let _panic_drain = xiaohu_core::logging::DrainOnPanic;
    let result = run_cli();
    xiaohu_core::logging::flush();
    result
}

fn run_cli() -> Result<()> {
    // 1. Load `victory-settings.txt` and map `VICTORY_*` -> `XIAOHU_*` toggles
    //    strictly while single-threaded, never overriding explicit process env.
    // SAFETY: first operation in `main()` before any threads exist.
    let settings_report = unsafe { xiaohu_core::config::load_victory_settings_at_startup() };
    xiaohu_gpu::shader_replace::set_build_manifest(SHADER_REPLACE_MANIFEST);

    let cli = Cli::parse();
    let is_run = matches!(cli.command, Command::Run { .. });
    // Wait for any relaunched predecessor before `own_log::keep()` or trace/log
    // startup so the child cannot race on `logs\play.log` or truncate a shared
    // `XIAOHU_ZONE_TRACE` file; if exit is not confirmed, drop `XIAOHU_ZONE_TRACE`.
    let relaunch_state = prepare_relaunch(
        is_run,
        xiaohu_hle::modules::lifecycle::wait_for_previous,
        || {
            let had_trace = std::env::var_os("XIAOHU_ZONE_TRACE").is_some();
            // SAFETY: single-threaded startup before logging, Tracy, or title threads read the env.
            unsafe { std::env::remove_var("XIAOHU_ZONE_TRACE") };
            had_trace
        },
    );

    // A `run` started directly from a package `bin` folder without a launcher
    // redirect keeps stdout and stderr in `<package>\logs\play.log` from its
    // first line on, before `agility::choose()` and logging startup.
    if is_run {
        own_log::keep();
    }

    if matches!(cli.command, Command::SettingsSchema) {
        use std::io::Write as _;
        let json = xiaohu_hle::settings::menu_schema_json();
        let _ = std::io::stdout().write_all(json.as_bytes());
        return Ok(());
    }
    // As quick and quiet: the launcher asks at every opening, and reads the answer.
    if let Command::Playthrough { action, data_dir } = &cli.command {
        return playthrough_cmd::run(action, data_dir.as_deref());
    }

    // 2. Apply single-threaded startup overrides for `play` / `run --execute`
    //    (CLI --set, hardware <20 GB RAM / <8.5 GB & 10 GB VRAM safe defaults,
    //    and default `%LOCALAPPDATA%\victory\logs\xiaohu-v3-*.log` file).
    let mut hardware_summary: Option<HardwareSummary> = None;
    let mut active_log_path: Option<PathBuf> = None;
    let mut amd_try: Option<amd_try::Applied> = None;
    let mut wine_start: Option<wine_start::Applied> = None;

    match &cli.command {
        Command::Play {
            dlss,
            framegen,
            fg_type,
            fps,
            set,
            ..
        } => {
            // SAFETY: single-threaded startup before logging or worker threads start.
            unsafe {
                apply_play_cli_overrides(
                    dlss.as_deref(),
                    *framegen,
                    fg_type.as_deref(),
                    *fps,
                    set,
                )?;
            }
        }
        #[cfg(windows)]
        Command::ReplayCompute { set, .. } => {
            // Apply `--set NAME=VALUE` before logging and any OnceLock shader/GPU switch reads.
            // SAFETY: single-threaded startup before worker threads exist.
            unsafe {
                apply_play_cli_overrides(None, None, None, None, set)?;
            }
        }
        _ => {}
    }
    // After the switches it reads and before the first look at the card (in the
    // hardware profile and the ray tracing check below): that asks DXGI, and a
    // tool's `dxgi.dll` beside the program may load `d3d12.dll` then, which
    // reads the version at once.
    agility::choose();

    match &cli.command {
        Command::Run {
            execute: true,
            stream_budget,
            ram_16gb,
            no_ram_16gb,
            card_8gb,
            no_card_8gb,
            card_12gb,
            no_card_12gb,
            ..
        } => {
            if *no_card_12gb {
                // SAFETY: single-threaded startup before logging or worker threads start.
                unsafe { std::env::set_var("XIAOHU_CARD12_PROFILE", "0") };
            } else if *card_12gb {
                // SAFETY: single-threaded startup before logging or worker threads start.
                unsafe { std::env::set_var("XIAOHU_CARD12_PROFILE", "1") };
            }
            // SAFETY: single-threaded startup before logging or worker threads start.
            amd_try = unsafe { amd_try::apply() };
            // SAFETY: single-threaded startup before logging or worker threads start.
            hardware_summary = Some(unsafe {
                prepare_hardware_profile(
                    *ram_16gb,
                    *no_ram_16gb,
                    *card_8gb,
                    *no_card_8gb,
                    *stream_budget,
                    &settings_report.explicit_env_keys,
                )
            });
            active_log_path = unsafe { prepare_run_log_env() };
        }
        Command::Play {
            stream_budget,
            ram_16gb,
            no_ram_16gb,
            card_8gb,
            no_card_8gb,
            card_12gb,
            no_card_12gb,
            ..
        } => {
            if *no_card_12gb {
                // SAFETY: single-threaded startup before logging or worker threads start.
                unsafe { std::env::set_var("XIAOHU_CARD12_PROFILE", "0") };
            } else if *card_12gb {
                // SAFETY: single-threaded startup before logging or worker threads start.
                unsafe { std::env::set_var("XIAOHU_CARD12_PROFILE", "1") };
            }
            // SAFETY: single-threaded startup before logging or worker threads start.
            amd_try = unsafe { amd_try::apply() };
            hardware_summary = Some(unsafe {
                prepare_hardware_profile(
                    *ram_16gb,
                    *no_ram_16gb,
                    *card_8gb,
                    *no_card_8gb,
                    *stream_budget,
                    &settings_report.explicit_env_keys,
                )
            });
            active_log_path = unsafe { prepare_run_log_env() };
        }
        _ => {}
    }
    let decides_rays = matches!(
        cli.command,
        Command::Run { execute: true, .. } | Command::Play { .. } | Command::Preload { .. }
    );
    let rays_kept_off = if decides_rays {
        // SAFETY: single-threaded startup before logging or worker threads start.
        unsafe { keep_ray_tracing_off(hardware_summary.as_ref()) }
    } else {
        None
    };
    if let (Some(direct), Some(hardware)) = (cli.command.launch_gate_request(), &hardware_summary) {
        // SAFETY: single-threaded startup before logging or worker threads start.
        wine_start = unsafe { wine_start::apply(direct, &hardware.info, &settings_report) };
    }

    xiaohu_core::logging::init();
    if let Some(applied) = &amd_try {
        applied.report();
    }
    if let Some(applied) = &wine_start {
        applied.report();
    }
    if let Some(card) = &rays_kept_off {
        tracing::warn!(
            card,
            "ray tracing: asked for, but this card has none of the kind the game's rays need (DirectX ray tracing tier 1.1): it stays off (XIAOHU_RT_CARD_CHECK=0 leaves it as chosen)"
        );
    }
    if let RelaunchState::Unconfirmed { disabled_zone_trace } = relaunch_state {
        if disabled_zone_trace {
            tracing::warn!(
                "relaunch: predecessor exit was not confirmed; disabling shared XIAOHU_ZONE_TRACE output for this run"
            );
        } else {
            tracing::warn!(
                "relaunch: predecessor exit was not confirmed; continuing launch without waiting longer"
            );
        }
    }
    #[cfg(feature = "diagnostics")]
    let _trace = {
        struct Flush;
        impl Drop for Flush {
            fn drop(&mut self) {
                xiaohu_tracy::flush();
            }
        }
        Flush
    };
    xiaohu_gpu::init_simulate_vram();
    xiaohu_core::sim_pc::report();
    xiaohu_core::host_call::init_layout();
    xiaohu_gpu::init_ambient_gather_tile128();
    xiaohu_gpu::init_skip_unregistered_heap_snapshot();
    xiaohu_gpu::init_fg_skip_unused_clock();
    xiaohu_gpu::init_reuse_copy_bounce();
    xiaohu_gpu::init_defer_sampler_padding();
    xiaohu_gpu::init_block_layout_compare();
    xiaohu_gpu::init_mips_wave_barriers();
    xiaohu_gpu::init_stream_fast();
    xiaohu_gpu::init_desc_read_yield();
    xiaohu_gpu::init_stand_prefetch();
    xiaohu_gpu::init_thin_early_large();
    xiaohu_gpu::init_thin_tail_boost();
    xiaohu_gpu::init_pager_slot_protect();
    xiaohu_gpu::init_texevents_defer_blocked();
    xiaohu_gpu::init_dstorage_barrier_prio();
    xiaohu_gpu::init_dstorage_land_protect();
    xiaohu_gpu::init_load_boost();
    xiaohu_gpu::init_dstorage_zlib_lru();
    xiaohu_gpu::init_fence_wake_direct();
    xiaohu_gpu::init_pipeline_ahead();
    xiaohu_gpu::init_alias_share_strict();
    xiaohu_gpu::init_alloc_off_frame();
    xiaohu_gpu::init_alias_share_narrow();
    xiaohu_gpu::init_alias_share_by_need();
    xiaohu_gpu::init_alias_init();
    xiaohu_gpu::init_alias_refresh_epoch();
    xiaohu_gpu::init_pool_pack();
    xiaohu_gpu::init_small_tex_align();
    xiaohu_gpu::init_lazy_depth_twins();
    xiaohu_gpu::init_full_view_clear();
    xiaohu_gpu::init_scoped_barriers();
    xiaohu_gpu::init_barrier_drop_covered();
    xiaohu_gpu::init_indirect_coalesce();
    xiaohu_gpu::init_indirect_clamp_narrow();
    xiaohu_gpu::init_barrier_narrow_buffers();
    xiaohu_gpu::init_rt_shadow_product();
    xiaohu_gpu::init_barrier_dirty_stages();
    xiaohu_gpu::init_thin_pool_split();
    xiaohu_gpu::init_table_word_intern();
    xiaohu_gpu::init_vram_governor();
    xiaohu_gpu::init_cardmem_fast_lower();
    xiaohu_gpu::init_vram_stock();
    xiaohu_gpu::init_upload_prep_offthread();
    xiaohu_gpu::init_ram_trim();
    xiaohu_gpu::init_cache_disk_reserve();
    xiaohu_gpu::init_bg_commit();
    xiaohu_gpu::init_rt_fast_trace();
    xiaohu_gpu::init_rt_tlas_fast_build();
    xiaohu_gpu::init_rt_fast_barriers();
    xiaohu_gpu::init_warm_siblings();
    xiaohu_gpu::init_tex_refill_dedup();
    xiaohu_gpu::init_replay_capture();
    xiaohu_gpu::init_vram_watermarks();
    xiaohu_gpu::init_fg_compact();
    xiaohu_gpu::init_twin_scratch();
    xiaohu_gpu::init_sampler_sanitize();
    xiaohu_gpu::init_small_card_stream_guard();
    xiaohu_gpu::init_compute_spec();
    xiaohu_gpu::init_keep_empty_tex_heaps();
    xiaohu_gpu::init_capture_full();
    xiaohu_gpu::init_capture_async();
    xiaohu_gpu::init_preresolve_world_gate();
    xiaohu_gpu::init_watch_index_no_stall();
    xiaohu_gpu::init_direct_bindings_fast();
    xiaohu_gpu::init_hitch_subphase();
    xiaohu_gpu::init_shared_buf_pool();
    xiaohu_gpu::init_cardmap_buf_pool();
    xiaohu_gpu::init_dlss_precreate();
    xiaohu_gpu::init_scratch_prewarm();
    xiaohu_gpu::init_cmd_prewarm();
    xiaohu_gpu::init_mesh_warm_early();
    xiaohu_gpu::init_helper_prewarm();
    xiaohu_gpu::init_hitch_waits();
    xiaohu_gpu::init_submit_sweep_budget();
    xiaohu_gpu::init_sweep_budget();
    xiaohu_gpu::init_heap_grow_ahead();
    xiaohu_gpu::init_cmd_alloc_spare();
    xiaohu_gpu::init_tex_obj_ahead();
    xiaohu_gpu::init_rt_post_scoped_barriers();
    xiaohu_gpu::init_card_staging_32mb();
    xiaohu_gpu::init_scratch_on_card();
    xiaohu_gpu::init_tex_worker_pools();
    xiaohu_gpu::init_discard_zero();
    xiaohu_gpu::init_vsync_divisor_hold();
    xiaohu_gpu::init_fsr_kept_timer();
    xiaohu_gpu::init_defer_empty_drops();
    xiaohu_gpu::init_upload_heap_keep();
    xiaohu_gpu::init_test_free_ram();
    xiaohu_gpu::init_alias_hdr_isolate();
    xiaohu_gpu::init_alias_zero_targets();
    xiaohu_gpu::init_alias_lists_let_go();
    xiaohu_gpu::init_reflex_feed();
    xiaohu_hle::modules::dstorage::init_staging_warm();
    if let Some(direct) = cli.command.launch_gate_request() {
        if !launch_gate::check(true, direct, &settings_report).is_allowed() {
            launch_gate::refuse_and_exit();
        }
        process_priority::apply_once();
        xiaohu_core::threads::init_critical_threads();
    }
    // (After the gate: it ends the process without dropping anything.)
    let _console = matches!(cli.command, Command::Run { .. } | Command::Play { .. } | Command::Preload { .. })
        .then(console_mode::without_quick_edit);
    xiaohu_tracy::thread_name("xiaohu-main");
    xiaohu_tracy::wait_for_profiler();
    xiaohu_core::i18n::initialize(cli.lang.as_deref());

    if let Some(ref settings_file) = settings_report.file {
        tracing::info!(
            path = %settings_file.display(),
            entries = settings_report.file_entries,
            applied = settings_report.env_applied,
            "{}: loaded victory-settings.txt",
            xiaohu_core::version::brand()
        );
    }

    match cli.command {
        Command::Inspect {
            file,
            imports,
            exports,
        } => inspect::run(&file, imports, exports),
        Command::Census {
            paths,
            strict,
            missing,
        } => census::run(paths, strict, missing),
        Command::LibExports { lib, list } => inspect::lib_exports(&lib, list),
        Command::ShaderInfo {
            paths,
            verbose,
            disasm,
        } => shader::run(paths, verbose || disasm, disasm),
        Command::Translate {
            paths,
            validate,
            pipelines,
            list,
            jobs,
        } => {
            // `XIAOHU_VIEW_LIMIT=<null slot>`: translate as on a host whose view heap is capped
            // there, with the end of the title's slots that follows from it.
            if let Some(n) =
                view_limit_from_env(std::env::var("XIAOHU_VIEW_LIMIT").ok().as_deref())
            {
                xiaohu_hle::translate_as_host(n);
            }
            translate::run(paths, validate, pipelines, list, jobs.map(std::num::NonZeroUsize::get))
        }
        Command::Preload {
            game_dir,
            jobs,
            again,
            used,
            all,
            cancel_file,
            ..
        } => {
            if preload::run(game_dir, jobs, again, used, all, cancel_file)? == preload::PreloadOutcome::Cancelled {
                xiaohu_core::logging::flush_on_termination();
                console_mode::put_back();
                std::process::exit(130);
            }
            Ok(())
        }
        Command::ExportCommon {
            caches,
            includes,
            out,
        } => preload::export_common(caches, includes, &out),
        Command::ExportFirstUse {
            caches,
            includes,
            out,
        } => preload::export_first_use(caches, includes, &out),
        Command::ExportArchiveRecipes { caches, out } => {
            preload::export_archive_recipes(caches, &out)
        }
        Command::ShaderKey {
            settings,
            probe_cache,
        } => preload::shader_key(settings.as_deref(), probe_cache, &settings_report.explicit_env_keys),
        Command::ShaderDigestManifest {
            shaders,
            out,
            quad,
            jobs,
            prev_sources,
            merge,
            print_sources_digest,
            sources_digest_of,
            card,
            wide_heap,
        } => preload::build_shader_manifest(
            shaders.as_deref(),
            out.as_deref(),
            quad,
            jobs,
            prev_sources,
            merge,
            print_sources_digest,
            sources_digest_of.as_deref(),
            card.as_deref(),
            wide_heap,
        ),
        Command::Run {
            exe,
            unimplemented,
            strict,
            execute,
            console,
            stream_budget,
            card_budget,
            title_args,
            ..
        } => {
            // The one it runs as, which the environment may name (`XIAOHU_CONSOLE`), for the header too.
            let console = resolve_run_console(console);
            // The log's first lines: which xiaohu this is and what it runs on.
            header::print(&run_options(unimplemented, strict, execute, Some(console), stream_budget, card_budget, title_args.len()));
            // Save the real executable path, then apply the mod alias before
            // querying the driver. Loading `nvapi64.dll` can pull in a
            // `winmm.dll` proxy beside the executable as its own dependency.
            // A proxy or mod reads the process' name once, in its `DllMain`, so
            // `XIAOHU_HOST_NAME` (see `host_name::apply`) has to be in place by
            // then, or a patch gated on that name stays off.
            #[cfg(windows)]
            let own = nvprofile::own_path();
            #[cfg(windows)]
            let own_exe = own
                .as_ref()
                .ok()
                .map(std::path::PathBuf::from)
                .or_else(|| std::env::current_exe().ok());
            #[cfg(not(windows))]
            let own_exe: Option<std::path::PathBuf> = None;
            let host = execute.then(host_name::apply);
            let (effective_stream_budget, effective_card_budget) = if let Some(host) = host {
                #[cfg(windows)]
                let read = nvprofile::startup_heap(own);
                #[cfg(not(windows))]
                let read: Option<advisor::HeapRead> = None;
                advisor::check(
                    read.as_ref(),
                    own_exe.as_deref(),
                    hardware_summary.as_ref().and_then(|h| h.info.vram_mb),
                );
                mods::load_all(host);
                (resolve_stream_budget(stream_budget), resolve_card_budget(card_budget))
            } else {
                (stream_budget, resolve_card_budget(card_budget))
            };
            #[cfg(feature = "diagnostics")]
            xiaohu_hle::modules::lifecycle::on_orderly_shutdown(Box::new(xiaohu_tracy::flush));
            xiaohu_gpu::present_trace::init();
            xiaohu_hle::modules::lifecycle::on_orderly_shutdown(Box::new(xiaohu_gpu::present_trace::flush));
            xiaohu_hle::modules::lifecycle::on_orderly_shutdown(Box::new(xiaohu_gpu::pipeline::note_orderly_end));
            xiaohu_hle::modules::lifecycle::on_orderly_shutdown(Box::new(xiaohu_gpu::tuner::ends));
            xiaohu_hle::modules::lifecycle::on_orderly_shutdown(Box::new(|| {
                let _ = xiaohu_gpu::capture::flush_async(std::time::Duration::from_secs(5));
            }));
            run::run(
                &exe,
                unimplemented,
                strict,
                execute,
                console,
                effective_stream_budget,
                effective_card_budget,
                hardware_summary.as_ref(),
                active_log_path.as_deref(),
                &title_args,
            )
        }
        Command::Play {
            exe,
            console,
            series_s,
            unimplemented,
            strict,
            stream_budget,
            card_budget,
            title_args,
            ..
        } => {
            // Save the real executable path, then apply the mod alias before
            // querying the driver (see `host_name::apply`).
            #[cfg(windows)]
            let own = nvprofile::own_path();
            #[cfg(windows)]
            let own_exe = own
                .as_ref()
                .ok()
                .map(std::path::PathBuf::from)
                .or_else(|| std::env::current_exe().ok());
            #[cfg(not(windows))]
            let own_exe: Option<std::path::PathBuf> = None;
            let host = host_name::apply();
            #[cfg(windows)]
            let read = nvprofile::startup_heap(own);
            #[cfg(not(windows))]
            let read: Option<advisor::HeapRead> = None;
            let exe = resolve_play_exe(exe)?;
            let console = resolve_play_console(console, series_s);
            // The log's first lines: which xiaohu this is and what it runs on.
            // (By its own path: `host_name::apply` above may have given the program another name.)
            header::print_for(
                own_exe.as_deref(),
                &run_options(unimplemented, strict, true, Some(console), stream_budget, card_budget, title_args.len()),
            );
            advisor::check(
                read.as_ref(),
                own_exe.as_deref(),
                hardware_summary.as_ref().and_then(|h| h.info.vram_mb),
            );
            mods::load_all(host);
            #[cfg(feature = "diagnostics")]
            xiaohu_hle::modules::lifecycle::on_orderly_shutdown(Box::new(xiaohu_tracy::flush));
            xiaohu_gpu::present_trace::init();
            xiaohu_hle::modules::lifecycle::on_orderly_shutdown(Box::new(xiaohu_gpu::present_trace::flush));
            xiaohu_hle::modules::lifecycle::on_orderly_shutdown(Box::new(xiaohu_gpu::pipeline::note_orderly_end));
            xiaohu_hle::modules::lifecycle::on_orderly_shutdown(Box::new(xiaohu_gpu::tuner::ends));
            xiaohu_hle::modules::lifecycle::on_orderly_shutdown(Box::new(|| {
                let _ = xiaohu_gpu::capture::flush_async(std::time::Duration::from_secs(5));
            }));
            #[cfg(xiaohu_pgo_generate)]
            xiaohu_hle::modules::lifecycle::on_orderly_shutdown(Box::new(|| {
                unsafe extern "C" {
                    fn __llvm_profile_write_file() -> i32;
                }
                // SAFETY: build.rs emits this cfg only if Cargo passes
                // -Cprofile-generate, which links this LLVM runtime symbol.
                let status = unsafe { __llvm_profile_write_file() };
                if status != 0 {
                    tracing::warn!(status, "PGO: could not write the training profile");
                }
            }));
            let effective_stream_budget = resolve_stream_budget(stream_budget);
            let effective_card_budget = resolve_card_budget(card_budget);
            run::run(
                &exe,
                unimplemented,
                strict,
                true,
                console,
                effective_stream_budget,
                effective_card_budget,
                hardware_summary.as_ref(),
                active_log_path.as_deref(),
                &title_args,
            )
        }
        Command::Config => show_config(&settings_report),
        Command::SettingsSchema => unreachable!("handled before startup logging"),
        Command::ZipLogs => ziplogs::run(),
        Command::ImportSave {
            path,
            data_dir,
            title_id,
        } => save_import::run(&path, data_dir.as_deref(), &title_id),
        Command::Playthrough { .. } => unreachable!("handled before startup logging"),
        #[cfg(windows)]
        Command::Tdr { delay, reset } => tdr_cmd::command(delay, reset),
        #[cfg(windows)]
        Command::ReplayCompute {
            folder,
            runs,
            warp,
            filter,
            no_replace,
            ..
        } => xiaohu_gpu::replay::run_cli(xiaohu_gpu::replay::ReplayOptions {
            folder,
            runs: runs.max(1),
            warp,
            filter,
            no_replace,
            ..Default::default()
        }),
        #[cfg(windows)]
        Command::NvProfile {
            mb,
            isolate_dxcache,
            dxcache_dir,
            dxcache_mb,
            allow_existing_profile,
            remove,
            exes,
        } => {
            if remove {
                nvprofile::remove()
            } else if mb.is_some()
                || isolate_dxcache
                || dxcache_dir.is_some()
                || dxcache_mb.is_some()
                || allow_existing_profile
            {
                let dxcache_dir = if isolate_dxcache {
                    Some(nvprofile::prepare_dxcache_dir(
                        &nvprofile::default_dxcache_dir()?,
                    )?)
                } else if let Some(dir) = dxcache_dir {
                    Some(nvprofile::prepare_dxcache_dir(&dir)?)
                } else {
                    None
                };
                let opts = nvprofile::InstallOptions {
                    heap_mb: mb,
                    dxcache_dir,
                    dxcache_mb,
                    allow_existing_profile,
                };
                let own = nvprofile::own_name();
                let mut extra = exes;
                for alias in ["xiaohu.exe", "victory.exe"] {
                    if !extra.iter().any(|e| e.eq_ignore_ascii_case(alias)) {
                        extra.push(alias.to_owned());
                    }
                }
                let names = nvprofile::exe_names(Some(&own), &extra);
                let installed = nvprofile::install(&opts, &names);
                if let Err(error) = &installed
                    && error
                        .downcast_ref::<nvprofile::ExistingProfileRefused>()
                        .is_some()
                {
                    // Its own exit code so launchers and Fix-NVIDIA-ShaderHeap.cmd
                    // can tell an existing-profile refusal from other failures.
                    eprintln!("Error: {error:?}");
                    std::process::exit(advisor::NV_PROFILE_EXISTING_PROFILE_EXIT as i32);
                }
                installed
            } else {
                nvprofile::status(&exes)
            }
        }
    }
}

/// `xiaohu run`'s options in words, for the log's `launch` line: the ones
/// given, without the title's path or its arguments' text.
fn run_options(
    unimplemented: Unimplemented,
    strict: bool,
    execute: bool,
    console: Option<Console>,
    stream_budget: Option<u64>,
    card_budget: Option<u64>,
    title_args: usize,
) -> String {
    let mut options = Vec::new();
    match console {
        Some(Console::SeriesX) => options.push("--console series-x".to_owned()),
        Some(Console::SeriesS) => options.push("--console series-s".to_owned()),
        None => options.push("no --console (the settings menu's choice, else Series X)".to_owned()),
    }
    if execute {
        options.push("--execute".to_owned());
    }
    if strict {
        options.push("--strict".to_owned());
    }
    if matches!(unimplemented, Unimplemented::Zero) {
        options.push("--unimplemented zero".to_owned());
    }
    if let Some(mb) = stream_budget {
        options.push(format!("--stream-budget {mb}"));
    }
    if let Some(mb) = card_budget {
        options.push(format!("--card-budget {mb}"));
    }
    if title_args > 0 {
        options.push(format!("{title_args} arguments for the title"));
    }
    options.join(" ")
}

#[cfg(test)]
#[test]
fn run_options_are_said_without_the_titles_path() {
    assert_eq!(
        run_options(Unimplemented::Trap, false, true, Some(Console::SeriesS), None, Some(6144), 0),
        "--console series-s --execute --card-budget 6144"
    );
    assert_eq!(
        run_options(Unimplemented::Zero, true, false, None, Some(2500), None, 2),
        "no --console (the settings menu's choice, else Series X) --strict --unimplemented zero --stream-budget 2500 2 arguments for the title"
    );
}

fn describe_game_dir(path: Option<&std::path::Path>) -> String {
    match path {
        Some(p) if p.is_dir() => p.display().to_string(),
        Some(p) if p.is_file() => format!("{}  (expected a directory, got a file)", p.display()),
        Some(p) => format!("{}  (does not exist)", p.display()),
        None => "(not set)".to_owned(),
    }
}

fn title_profile_paths(
    data_dir: &Path,
    manifest: &str,
) -> Option<(u32, PathBuf, PathBuf, PathBuf)> {
    let title_id = xiaohu_hle::runtime::Title::from_manifest(manifest).id;
    (title_id != 0).then(|| {
        let profile = data_dir.join(format!("{title_id:08X}"));
        (
            title_id,
            profile.clone(),
            profile.join("saves"),
            profile.join("storage"),
        )
    })
}

fn show_config(settings_report: &xiaohu_core::config::SettingsLoadReport) -> Result<()> {
    let cfg = xiaohu_core::Config::load()?;
    let home = xiaohu_core::config::home_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "(unresolved)".to_owned());
    let game = describe_game_dir(cfg.game_dir.as_deref());
    let settings_file = match &settings_report.file {
        Some(p) => format!(
            "{} ({} entries, {} env applied)",
            p.display(),
            settings_report.file_entries,
            settings_report.env_applied
        ),
        None => "(not found)".to_owned(),
    };
    let tag = xiaohu_core::i18n::language();
    let lang_name = xiaohu_core::i18n::language_name(tag).unwrap_or(tag);
    let hw = advisor::detect_hardware();

    println!("{} configuration", xiaohu_core::version::brand());
    println!("language    : {tag} ({lang_name})");
    println!("home_dir    : {home}");
    println!("settings    : {settings_file}");
    println!("game_dir    : {game}");
    let effective_cache = cfg.effective_cache_dir().to_path_buf();
    println!("data_dir    : {}  (saves — Xiaohu v2.3 compatible)", cfg.data_dir.display());
    if let Some(ref fallback) = cfg.cache_fallback {
        if effective_cache == *fallback {
            println!(
                "cache_dir   : {}  (fallback — game-volume cache {} unavailable)",
                effective_cache.display(),
                cfg.cache_dir.display()
            );
        } else {
            println!(
                "cache_dir   : {}  (game-volume opt-in; fallback: {})",
                effective_cache.display(),
                fallback.display()
            );
        }
    } else {
        println!("cache_dir   : {}  (v3 cache — isolated from v2.3)", effective_cache.display());
    }
    println!("logs_dir    : {}", cfg.logs_dir.display());
    let title_paths = cfg
        .game_dir
        .as_deref()
        .and_then(xiaohu_game::manifest::find_title_manifest)
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|manifest| title_profile_paths(&cfg.data_dir, &manifest));
    if let Some((title_id, profile, saves, storage)) = title_paths {
        println!("title_id    : {title_id:08X}");
        println!("profile_dir : {}", profile.display());
        println!("saves_dir   : {}", saves.display());
        println!("storage_dir : {}", storage.display());
    } else {
        println!(
            "save_paths  : (unresolved; XIAOHU_GAME_DIR / VICTORY_GAME_DIR must contain MicrosoftGame.config with Game/TitleId)"
        );
    }
    if let Some(ram_mb) = hw.ram_mb {
        let tier = if advisor::ram_16gb_active(false, false, Some(ram_mb)) {
            " (<20 GB: 16 GB safe defaults auto)"
        } else {
            " (standard)"
        };
        println!("system_ram  : {ram_mb} MB{tier}");
    }
    if let (Some(name), Some(vram_mb)) = (hw.gpu_name, hw.vram_mb) {
        let tier = match advisor::vram_tier(false, false, Some(vram_mb)) {
            VramTier::Card8Gb => " (<8.5 GB: 8 GB safe defaults auto)",
            VramTier::Card10Gb => " (10 GB tier auto)",
            VramTier::Standard => " (standard)",
        };
        println!("gpu         : {name} ({vram_mb} MB VRAM){tier}");
    }
    // The pipeline folder as `run` picks it (`run::pipelines_dir`), shown
    // without making it. Its settings file is the title's (or
    // `XIAOHU_SETTINGS_INI`), named by the game folder's manifest.
    let settings = std::env::var_os("XIAOHU_SETTINGS_INI")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            let game = cfg.game_dir.as_deref()?;
            let manifest_path = xiaohu_game::manifest::find_title_manifest(game)?;
            let manifest = std::fs::read_to_string(manifest_path).ok()?;
            let title = xiaohu_hle::runtime::Title::from_manifest(&manifest);
            Some(cfg.data_dir.join(format!("{:08X}", title.id)).join("settings.ini"))
        });
    let setting = settings
        .as_deref()
        .and_then(|s| xiaohu_hle::settings::layer_value(s, "pipeline_cache_dir"));
    let env = std::env::var_os("XIAOHU_PIPELINE_CACHE_DIR")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("VICTORY_PIPELINE_CACHE_DIR"));
    let (pipelines, from) = pipelines_shown(&effective_cache, env.as_deref(), setting.as_deref(), settings.as_deref());
    println!("pipelines   : {}  ({from})", pipelines.display());
    for p in cfg
        .game_dir
        .iter()
        .chain([&effective_cache, &cfg.data_dir, &cfg.logs_dir, &pipelines])
    {
        if let Err(e) = xiaohu_core::ensure_outside_repo(p) {
            println!("POLICY VIOLATION: {e}");
        }
    }
    Ok(())
}

/// The pipeline folder `run` uses and what chose it
/// (`xiaohu_core::config::pipelines_override`: the environment's, then the
/// title's settings file `settings`, else the cache's `pipelines`). A
/// folder `run` cannot make or finds inside the source tree is said
/// there, and the cache's is used.
fn pipelines_shown(
    cache_dir: &Path,
    env: Option<&std::ffi::OsStr>,
    setting: Option<&str>,
    settings: Option<&Path>,
) -> (PathBuf, String) {
    use xiaohu_core::config::{PipelinesFrom, pipelines_override};
    match pipelines_override(env, setting) {
        Some((dir, PipelinesFrom::Env)) => (dir, "from XIAOHU_PIPELINE_CACHE_DIR".to_owned()),
        Some((dir, PipelinesFrom::Settings)) => (
            dir,
            format!(
                "from pipeline_cache_dir in {}",
                settings.map_or("settings.ini".into(), |s| s.display().to_string())
            ),
        ),
        None => (cache_dir.join("pipelines"), "the cache's pipelines folder, the default".to_owned()),
    }
}

#[cfg(test)]
#[test]
fn config_shows_the_pipeline_folder_run_uses() {
    use std::ffi::OsStr;
    let cache = Path::new(r"D:\cache");
    let ini = Path::new(r"D:\data\7952987A\settings.ini");
    let (dir, from) = pipelines_shown(cache, Some(OsStr::new(r"E:\pc")), Some(r"F:\pc"), Some(ini));
    assert_eq!((dir.as_path(), from.as_str()), (Path::new(r"E:\pc"), "from XIAOHU_PIPELINE_CACHE_DIR"));
    let (dir, from) = pipelines_shown(cache, Some(OsStr::new("")), Some(r"F:\pc"), Some(ini));
    assert_eq!(dir, Path::new(r"F:\pc"));
    assert_eq!(from, r"from pipeline_cache_dir in D:\data\7952987A\settings.ini");
    let (dir, from) = pipelines_shown(cache, None, None, Some(ini));
    assert_eq!((dir, from.as_str()), (cache.join("pipelines"), "the cache's pipelines folder, the default"));
}

#[cfg(test)]
#[test]
fn translate_requires_a_positive_worker_count() {
    let zero = Cli::try_parse_from(["xiaohu", "translate", "--jobs", "0"]);
    assert_eq!(zero.err().unwrap().kind(), clap::error::ErrorKind::ValueValidation);
    assert!(Cli::try_parse_from(["xiaohu", "translate", "--jobs", "1"]).is_ok());
    assert!(Cli::try_parse_from(["xiaohu", "translate"]).is_ok());
}

/// Paths given on the command line, or the game directory (`XIAOHU_GAME_DIR` / `VICTORY_GAME_DIR`).
pub(crate) fn default_paths(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    use anyhow::Context;

    let paths = if paths.is_empty() {
        vec![
            xiaohu_core::Config::load()?
                .game_dir
                .context("no paths given and neither XIAOHU_GAME_DIR nor VICTORY_GAME_DIR is set")?,
        ]
    } else {
        paths
    };
    for root in &paths {
        std::fs::metadata(root).with_context(|| format!("opening scan root {}", root.display()))?;
    }
    Ok(paths)
}

#[cfg(test)]
#[test]
fn scans_report_a_missing_root_even_when_another_exists() {
    let file = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let missing = file.join("missing");
    assert!(default_paths(vec![file.clone()]).is_ok());
    let err = default_paths(vec![file, missing.clone()]).unwrap_err();
    assert!(err.to_string().contains(&*missing.to_string_lossy()));
}

#[cfg(test)]
mod tests {
    use super::*;

    // Startup changes the environment. Run it in a child with a scratch settings file.
    fn startup_case(test: &str, file: &str, vars: &[(&str, &str)]) {
        let path = std::env::temp_dir().join(format!("xiaohu-{test}-{}.txt", std::process::id()));
        std::fs::write(&path, file).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        for (key, _) in std::env::vars_os() {
            let name = key.to_string_lossy().to_ascii_uppercase();
            if name.starts_with("XIAOHU_") || name.starts_with("VICTORY_") {
                child.env_remove(key);
            }
        }
        let out = child
            .args(["--exact", &format!("tests::{test}"), "--test-threads=1", "--nocapture"])
            .env("XIAOHU_SETTINGS_FILE", &path)
            .envs(vars.iter().copied())
            .output()
            .unwrap();
        std::fs::remove_file(path).unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed;"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn only_saved_framegen_is_held_on_8gb() {
        const CASE: &str = "TEST_ONLY_SAVED_FRAMEGEN_CASE";
        let Ok(case) = std::env::var(CASE) else {
            for case in ["saved", "alias", "framegen", "set"] {
                let mut vars = vec![(CASE, case)];
                let file = if case == "alias" {
                    vars.push(("VICTORY_MVFG", "4x"));
                    ""
                } else {
                    "XIAOHU_FRAME_GENERATION=4x\nXIAOHU_FRAME_GENERATOR=mvfg\n"
                };
                startup_case("only_saved_framegen_is_held_on_8gb", file, &vars);
            }
            return;
        };
        let _home = xiaohu_core::test_home::TestHome::new("only-saved-framegen");
        let mut sets = Vec::new();
        if case == "set" {
            sets.push("XIAOHU_FRAME_GENERATION=4x".to_owned());
        }
        // SAFETY: this child runs only the startup test, on one thread.
        let report = unsafe {
            let report = xiaohu_core::config::load_victory_settings_at_startup();
            apply_play_cli_overrides(None, (case == "framegen").then_some(4), None, None, &sets).unwrap();
            report
        };
        let env: BTreeMap<_, _> = std::env::vars().collect();
        assert_eq!(env["XIAOHU_FRAME_GENERATION"], "4x");
        assert_eq!(env["XIAOHU_FRAME_GENERATOR"], "mvfg");
        let keys = explicit_profile_keys(&report.explicit_env_keys, None);
        let held = saved_framegen::hold_here(&env, &keys, None, 8192).map(|(count, _)| count);
        assert_eq!(held.as_deref(), (case == "saved").then_some("2x"), "{case}");
    }

    #[test]
    fn fps_1000_overrides_a_saved_cap_before_set() {
        const CHILD: &str = "TEST_FPS_1000_OVERRIDE";
        if std::env::var_os(CHILD).is_none() {
            startup_case("fps_1000_overrides_a_saved_cap_before_set", "VICTORY_FPS_CAP=30\n", &[(CHILD, "1")]);
            return;
        }
        let _home = xiaohu_core::test_home::TestHome::new("fps-1000");
        let rate = || std::env::var("XIAOHU_FRAME_RATE").unwrap();
        // SAFETY: this child runs only the startup test, on one thread.
        unsafe {
            let _ = xiaohu_core::config::load_victory_settings_at_startup();
            assert_eq!(rate(), "30");
            apply_play_cli_overrides(None, None, None, Some(1000), &[]).unwrap();
            assert_eq!(rate(), "uncapped");
            let sets = ["XIAOHU_FRAME_RATE=60".to_owned()];
            apply_play_cli_overrides(None, None, None, Some(1000), &sets).unwrap();
            assert_eq!(rate(), "60");
        }
    }

    #[test]
    fn config_distinguishes_a_game_file_from_its_directory() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        assert_eq!(describe_game_dir(Some(dir)), dir.display().to_string());
        assert!(describe_game_dir(Some(&dir.join("Cargo.toml"))).contains("expected a directory"));
    }

    #[test]
    fn config_resolves_title_specific_save_and_storage_paths() {
        let data_dir = std::path::PathBuf::from("data");
        let manifest = "<Game><TitleId>7952987A</TitleId></Game>";
        let (title_id, profile, saves, storage) =
            title_profile_paths(&data_dir, manifest).expect("manifest has a title id");
        assert_eq!(title_id, 0x7952_987A);
        assert_eq!(profile, data_dir.join("7952987A"));
        assert_eq!(saves, profile.join("saves"));
        assert_eq!(storage, profile.join("storage"));
    }

    #[test]
    fn config_does_not_guess_save_paths_without_a_title_id() {
        assert!(title_profile_paths(std::path::Path::new("data"), "<Game/>").is_none());
    }

    #[test]
    fn cli_parses_all_subcommands_and_play_flags() {
        let play = Cli::try_parse_from([
            "xiaohu",
            "play",
            "--series-s",
            "--dlss",
            "performance",
            "--framegen",
            "2",
            "--fg-type",
            "fsr",
            "--fps",
            "60",
            "--ram-16gb",
            "--set",
            "VICTORY_HW_RT=1",
        ])
        .unwrap();
        assert!(matches!(
            play.command,
            Command::Play {
                series_s: true,
                ram_16gb: true,
                framegen: Some(2),
                fps: Some(60),
                ..
            }
        ));

        let run = Cli::try_parse_from([
            "xiaohu",
            "run",
            "game_scarlett_master.exe",
            "--execute",
            "--ram-16gb",
            "--card-8gb",
        ])
        .unwrap();
        assert!(matches!(
            run.command,
            Command::Run {
                execute: true,
                ram_16gb: true,
                card_8gb: true,
                ..
            }
        ));

        for args in [
            &["xiaohu", "config"][..],
            &["xiaohu", "zip-logs"][..],
            &["xiaohu", "census"][..],
            &["xiaohu", "translate"][..],
            &["xiaohu", "shader-info"][..],
            &["xiaohu", "inspect", "foo.exe"][..],
            &["xiaohu", "lib-exports", "foo.lib"][..],
            &["xiaohu", "import-save", "C:\\saves"][..],
        ] {
            assert!(Cli::try_parse_from(args).is_ok(), "failed to parse {args:?}");
        }

        let import_default = Cli::try_parse_from(["xiaohu", "import-save", "backup.zip"]).unwrap();
        let Command::ImportSave {
            path,
            data_dir,
            title_id,
        } = import_default.command
        else {
            panic!("expected Command::ImportSave");
        };
        assert_eq!(path, PathBuf::from("backup.zip"));
        assert_eq!(data_dir, None);
        assert_eq!(title_id, save_import::DEFAULT_TITLE_ID);

        let import_custom = Cli::try_parse_from([
            "xiaohu",
            "import-save",
            "other-folder",
            "--data-dir",
            "custom-data",
            "--title-id",
            "1234ABCD",
        ])
        .unwrap();
        let Command::ImportSave {
            path,
            data_dir,
            title_id,
        } = import_custom.command
        else {
            panic!("expected Command::ImportSave");
        };
        assert_eq!(path, PathBuf::from("other-folder"));
        assert_eq!(data_dir, Some(PathBuf::from("custom-data")));
        assert_eq!(title_id, "1234ABCD");

        let preload_used = Cli::try_parse_from(["xiaohu", "preload", "--used"]).unwrap();
        assert!(matches!(
            preload_used.command,
            Command::Preload {
                used: true,
                all: false,
                ..
            }
        ));
        let preload_all = Cli::try_parse_from([
            "xiaohu",
            "preload",
            "--all",
            "--cancel-file",
            "stop.flag",
        ])
        .unwrap();
        assert!(matches!(
            preload_all.command,
            Command::Preload {
                used: false,
                all: true,
                cancel_file: Some(_),
                ..
            }
        ));
        let export = Cli::try_parse_from([
            "xiaohu",
            "export-common",
            "--cache",
            "c1",
            "--out",
            "shaders/common-pipelines.txt",
        ])
        .unwrap();
        assert!(matches!(export.command, Command::ExportCommon { .. }));
        let export_fu = Cli::try_parse_from([
            "xiaohu",
            "export-first-use",
            "--cache",
            "c1",
            "--include",
            "seed.txt",
            "--out",
            "shaders/first-use-pipelines.txt",
        ])
        .unwrap();
        assert!(matches!(export_fu.command, Command::ExportFirstUse { .. }));
        let export_arc = Cli::try_parse_from([
            "xiaohu",
            "export-archive-recipes",
            "--cache",
            "c1",
            "--out",
            "shaders/archive-pipelines.bin",
        ])
        .unwrap();
        assert!(matches!(export_arc.command, Command::ExportArchiveRecipes { .. }));
    }

    #[test]
    fn only_our_own_staging_size_yields_to_short_memory() {
        let given = |env: &[(&str, &str)]| {
            let env: BTreeMap<String, String> = env.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
            let mut out = Vec::new();
            staging_default(&env, &mut out);
            // The next profile finds it set.
            staging_default(&env, &mut out);
            out.into_iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>()
        };
        let ours = ["XIAOHU_DSTORAGE_STAGING_MB=64", "XIAOHU_DSTORAGE_STAGING_YIELDS=1"];
        assert_eq!(given(&[]), ours);
        assert_eq!(given(&[("XIAOHU_DSTORAGE_STAGING_MB", "")]), ours);
        assert!(given(&[("XIAOHU_DSTORAGE_STAGING_MB", "128")]).is_empty(), "a person's size is kept");
        assert_eq!(given(&[("XIAOHU_DSTORAGE_STAGING_YIELDS", "0")]), ours[..1]);
        assert_eq!(given(&[("VICTORY_DSTORAGE_STAGING_YIELDS", "0")]), ours[..1]);
    }

    #[test]
    fn hardware_safe_env_leaves_32gb_12gb_untouched_and_protects_16gb_8gb() {
        let empty_env = BTreeMap::new();
        let empty_explicit = BTreeSet::new();

        // 32 GB RAM + 12+ GB VRAM: ZERO overrides.
        assert!(
            compute_hardware_safe_env(
                false,
                VramTier::Standard,
                Some(12_010),
                16,
                &empty_env,
                &empty_explicit
            )
            .is_empty()
        );

        // 10 GB VRAM: only staging cap, NEVER sets XIAOHU_STREAM_BUDGET (10 GB untouched).
        let card10 = compute_hardware_safe_env(
            false,
            VramTier::Card10Gb,
            Some(10_076),
            16,
            &empty_env,
            &empty_explicit,
        );
        assert!(card10.contains(&("XIAOHU_DSTORAGE_STAGING_MB".to_owned(), "64".to_owned())));
        assert!(
            !card10.iter().any(|(k, _)| k == "XIAOHU_STREAM_BUDGET"),
            "10 GB VRAM must not receive an automatic stream budget"
        );

        // 16 GB RAM: bounds staging, preload threads, and decode workers without touching VRAM.
        let ram16 = compute_hardware_safe_env(
            true,
            VramTier::Standard,
            Some(16_384),
            16,
            &empty_env,
            &empty_explicit,
        );
        assert!(ram16.contains(&("XIAOHU_DSTORAGE_STAGING_MB".to_owned(), "64".to_owned())));
        assert!(ram16.contains(&("XIAOHU_DSTORAGE_STAGING_YIELDS".to_owned(), "1".to_owned())));
        assert!(ram16.contains(&("XIAOHU_PRELOAD_THREADS".to_owned(), "6".to_owned())));
        assert!(ram16.contains(&("XIAOHU_DSTORAGE_WORKERS".to_owned(), "6".to_owned())));
        for name in ["XIAOHU_DSTORAGE_WORKERS", "VICTORY_DSTORAGE_WORKERS", "DARNER_DSTORAGE_WORKERS"] {
            let named = BTreeMap::from([(name.to_owned(), "4".to_owned())]);
            let env =
                compute_hardware_safe_env(true, VramTier::Standard, Some(16_384), 16, &named, &empty_explicit);
            assert!(!env.iter().any(|(k, _)| k == "XIAOHU_DSTORAGE_WORKERS"), "the player's {name} stays");
        }
        assert!(!ram16.iter().any(|(k, _)| k == "XIAOHU_PIPELINE_LRU_CAP"));
        assert!(ram16.contains(&("XIAOHU_PIPELINE_DEDUP".to_owned(), "1".to_owned())));
        assert!(!ram16.iter().any(|(k, _)| k == "XIAOHU_LAZY_COMPUTE_PIPELINES"));
        assert!(ram16.contains(&("XIAOHU_PIPELINE_RAM_GUARD".to_owned(), "1".to_owned())));
        assert!(!ram16.iter().any(|(k, _)| k == "XIAOHU_STREAM_BUDGET"));

        // 6 GB VRAM (<= 6500 MB) without opt-in XIAOHU_CARD6_PROFILE: stream budget default is 2500 MB,
        // and RT/FG/texture detail are left untouched unless the player opts in.
        let card6 = compute_hardware_safe_env(
            false,
            VramTier::Card8Gb,
            Some(6_144),
            16,
            &empty_env,
            &empty_explicit,
        );
        assert!(card6.contains(&(
            "XIAOHU_STREAM_BUDGET".to_owned(),
            STREAM_BUDGET_6GB_MB.to_owned()
        )));
        assert!(!card6.iter().any(|(k, _)| k == "XIAOHU_HW_RT" || k == "XIAOHU_TEXTURE_DETAIL"));
        assert!(!card6.iter().any(|(k, _)| k == "XIAOHU_LAZY_DEPTH_TWINS" || k == "XIAOHU_KEPT_TRIM_BOUND"));

        // Opt-in XIAOHU_CARD6_PROFILE=1 applies the 6 GB bundle without overriding explicit user keys.
        let mut opt6_env = BTreeMap::new();
        opt6_env.insert("XIAOHU_CARD6_PROFILE".to_owned(), "1".to_owned());
        opt6_env.insert("XIAOHU_STREAM_BUDGET".to_owned(), "2800".to_owned());
        opt6_env.insert("XIAOHU_KEPT_TRIM_BOUND".to_owned(), "0".to_owned());
        let opt6 = compute_hardware_safe_env(
            false,
            VramTier::Standard,
            Some(12_288),
            16,
            &opt6_env,
            &empty_explicit,
        );
        assert!(opt6.contains(&("XIAOHU_CONSOLE".to_owned(), "series-s".to_owned())));
        assert!(opt6.contains(&("XIAOHU_HW_RT".to_owned(), "0".to_owned())));
        assert!(opt6.contains(&("XIAOHU_FRAME_GENERATION".to_owned(), "off".to_owned())));
        assert!(opt6.contains(&("XIAOHU_TEXTURE_DETAIL".to_owned(), "1".to_owned())));
        assert!(opt6.contains(&("XIAOHU_UPSCALER_SCALE".to_owned(), "0.5".to_owned())));
        assert!(!opt6.iter().any(|(k, _)| k == "XIAOHU_STREAM_BUDGET"));
        assert!(opt6.contains(&("XIAOHU_LAZY_DEPTH_TWINS".to_owned(), "1".to_owned())));
        assert!(!opt6.iter().any(|(k, _)| k == "XIAOHU_KEPT_TRIM_BOUND"));

        // 8 GB VRAM (> 6500 MB and < 8704 MB): sets safe 2500 MB stream budget default.
        let card8_default = compute_hardware_safe_env(
            false,
            VramTier::Card8Gb,
            Some(8_151),
            16,
            &empty_env,
            &empty_explicit,
        );
        assert!(card8_default.contains(&(
            "XIAOHU_STREAM_BUDGET".to_owned(),
            STREAM_BUDGET_8GB_MB.to_owned()
        )));

        // Explicit XIAOHU_STREAM_BUDGET / VICTORY_STREAM_BUDGET in env or settings is NEVER overridden.
        for budget_key in ["XIAOHU_STREAM_BUDGET", "VICTORY_STREAM_BUDGET"] {
            let mut from_settings = BTreeMap::new();
            from_settings.insert(budget_key.to_owned(), "3000".to_owned());
            let res_settings = compute_hardware_safe_env(
                false,
                VramTier::Card8Gb,
                Some(6_144),
                16,
                &from_settings,
                &empty_explicit,
            );
            assert!(
                !res_settings.iter().any(|(k, _)| k == "XIAOHU_STREAM_BUDGET"),
                "expected {budget_key} in settings to skip default stream budget"
            );

            let mut explicit_set = BTreeSet::new();
            explicit_set.insert(budget_key.to_owned());
            let res_explicit = compute_hardware_safe_env(
                false,
                VramTier::Card8Gb,
                Some(8_151),
                16,
                &empty_env,
                &explicit_set,
            );
            assert!(
                !res_explicit.iter().any(|(k, _)| k == "XIAOHU_STREAM_BUDGET"),
                "expected explicit {budget_key} to skip default stream budget"
            );
        }

        // Stream budget env resolver handles explicit MB values and opt-out values (`0`, `off`, `default`).
        assert_eq!(
            resolve_stream_budget_from_env(|k| (k == "XIAOHU_STREAM_BUDGET").then(|| "1500".to_owned())),
            Some(1500)
        );
        assert_eq!(
            resolve_stream_budget_from_env(|k| (k == "VICTORY_STREAM_BUDGET").then(|| "2500".to_owned())),
            Some(2500)
        );
        for disable in ["0", "off", "default"] {
            assert_eq!(
                resolve_stream_budget_from_env(|k| {
                    (k == "XIAOHU_STREAM_BUDGET").then(|| disable.to_owned())
                }),
                None,
                "expected {disable} to disable stream budget override"
            );
        }

        // Card budget env resolver handles explicit MB values and opt-out values (`0`, `off`, `default`).
        assert_eq!(
            resolve_card_budget_from_env(|k| (k == "XIAOHU_CARD_BUDGET").then(|| "7168".to_owned())),
            Some(7168)
        );
        assert_eq!(
            resolve_card_budget_from_env(|k| (k == "VICTORY_CARD_BUDGET").then(|| "6656".to_owned())),
            Some(6656)
        );
        for disable in ["0", "off", "default"] {
            assert_eq!(
                resolve_card_budget_from_env(|k| {
                    (k == "XIAOHU_CARD_BUDGET").then(|| disable.to_owned())
                }),
                None,
                "expected {disable} to disable card budget override"
            );
        }
    }
}

/// Parses the diagnostic null-slot override. Trim shell-added whitespace, as other XIAOHU switches do.
fn view_limit_from_env(value: Option<&str>) -> Option<u32> {
    value.and_then(|value| value.trim().parse().ok())
}

#[cfg(test)]
mod view_limit_tests {
    use super::view_limit_from_env;

    #[test]
    fn view_limit_accepts_shell_whitespace() {
        assert_eq!(view_limit_from_env(Some(" 1024 ")), Some(1024));
        assert_eq!(view_limit_from_env(Some("1024 ")), Some(1024));
        assert_eq!(view_limit_from_env(Some("\t1024\n")), Some(1024));
    }

    #[test]
    fn view_limit_ignores_missing_or_invalid_values() {
        for value in [None, Some(""), Some("   "), Some("abc"), Some("4294967296")] {
            assert_eq!(view_limit_from_env(value), None, "{value:?}");
        }
    }
}

#[cfg(test)]
mod budget_tests {
    use super::{
        Cli, RelaunchState, parse_budget_mb, prepare_relaunch, ray_tracing_asked,
        resolve_stream_budget_from_env,
    };
    use clap::Parser;

    #[test]
    fn relaunch_wait_disables_zone_trace_only_when_run_predecessor_is_unconfirmed() {
        let mut waited = false;
        let mut disabled = false;
        assert_eq!(
            prepare_relaunch(
                false,
                || {
                    waited = true;
                    false
                },
                || {
                    disabled = true;
                    true
                },
            ),
            RelaunchState::Ready
        );
        assert!(!waited);
        assert!(!disabled);

        let mut disabled = false;
        assert_eq!(
            prepare_relaunch(
                true,
                || true,
                || {
                    disabled = true;
                    true
                },
            ),
            RelaunchState::Ready
        );
        assert!(!disabled);

        assert_eq!(
            prepare_relaunch(true, || false, || true),
            RelaunchState::Unconfirmed {
                disabled_zone_trace: true
            }
        );
        assert_eq!(
            prepare_relaunch(true, || false, || false),
            RelaunchState::Unconfirmed {
                disabled_zone_trace: false
            }
        );
    }

    #[test]
    fn budget_parser_accepts_positive_values_without_shift_overflow() {
        assert_eq!(parse_budget_mb("1").unwrap(), 1);
        assert_eq!(parse_budget_mb("1048576").unwrap(), 1_048_576);
        assert!(parse_budget_mb("0").is_err());
        assert!(parse_budget_mb("1048577").is_err());
        assert!(parse_budget_mb("18446744073709551615").is_err());
    }

    #[test]
    fn run_and_play_budgets_reject_zero_and_values_above_one_tib() {
        for cmd in ["run", "play"] {
            for option in ["--stream-budget", "--card-budget"] {
                for value in ["0", "1048577"] {
                    let parsed = Cli::try_parse_from(["xiaohu", cmd, "game.exe", option, value]);
                    assert!(parsed.is_err(), "{cmd} {option} {value} should be rejected");
                }
            }
            assert!(
                Cli::try_parse_from([
                    "xiaohu",
                    cmd,
                    "game.exe",
                    "--stream-budget",
                    "1048576",
                    "--card-budget",
                    "1",
                ])
                .is_ok()
            );
        }
        assert_eq!(
            resolve_stream_budget_from_env(|k| {
                (k == "XIAOHU_STREAM_BUDGET").then(|| "1048577".to_owned())
            }),
            None
        );
    }

    #[test]
    fn write_stdout_line_ignores_broken_pipe() {
        struct ClosedPipe;
        impl std::io::Write for ClosedPipe {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "pipe closed"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut pipe = ClosedPipe;
        super::write_stdout_line(&mut pipe, format_args!("title exited with {}", 0));
        let mut buf = Vec::new();
        super::write_stdout_line(&mut buf, format_args!("hello {}", 42));
        assert_eq!(buf, b"hello 42\n");
    }

    #[cfg(windows)]
    #[test]
    fn nv_profile_remove_rejects_install_and_executable_arguments() {
        for extra in [
            vec!["--mb", "1024"],
            vec!["--isolate-dxcache"],
            vec!["--dxcache-dir", r"C:\cache\nv"],
            vec!["--dxcache-mb", "unlimited"],
            vec!["--allow-existing-profile"],
            vec!["--exe", "other.exe"],
        ] {
            let mut argv = vec!["xiaohu", "nv-profile", "--remove"];
            argv.extend(extra);
            let parsed = Cli::try_parse_from(argv);
            assert_eq!(
                parsed.err().unwrap().kind(),
                clap::error::ErrorKind::ArgumentConflict
            );
        }
        assert!(Cli::try_parse_from(["xiaohu", "nv-profile", "--remove"]).is_ok());
        assert!(
            Cli::try_parse_from(["xiaohu", "nv-profile", "--mb", "1024", "--exe", "other.exe"])
                .is_ok()
        );
    }

    #[cfg(windows)]
    #[test]
    fn nv_profile_dxcache_flags_validate_combinations_and_caps() {
        let conflict = Cli::try_parse_from([
            "xiaohu",
            "nv-profile",
            "--isolate-dxcache",
            "--dxcache-dir",
            r"C:\cache\nv",
        ]);
        assert_eq!(
            conflict.err().unwrap().kind(),
            clap::error::ErrorKind::ArgumentConflict
        );

        for bad_cap in ["0", "1024", "4095", "1048577"] {
            let parsed = Cli::try_parse_from(["xiaohu", "nv-profile", "--dxcache-mb", bad_cap]);
            assert_eq!(
                parsed.err().unwrap().kind(),
                clap::error::ErrorKind::ValueValidation,
                "cap {bad_cap} should be rejected"
            );
        }

        for ok_argv in [
            vec!["xiaohu", "nv-profile", "--isolate-dxcache"],
            vec!["xiaohu", "nv-profile", "--dxcache-dir", r"C:\cache\nv"],
            vec!["xiaohu", "nv-profile", "--dxcache-mb", "unlimited"],
            vec!["xiaohu", "nv-profile", "--dxcache-mb", "16384"],
            vec![
                "xiaohu",
                "nv-profile",
                "--mb",
                "2048",
                "--isolate-dxcache",
                "--dxcache-mb",
                "unlimited",
            ],
            vec![
                "xiaohu",
                "nv-profile",
                "--isolate-dxcache",
                "--allow-existing-profile",
            ],
            vec![
                "xiaohu",
                "nv-profile",
                "--mb",
                "2048",
                "--allow-existing-profile",
            ],
        ] {
            assert!(Cli::try_parse_from(ok_argv.clone()).is_ok(), "{ok_argv:?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn nv_profile_allow_existing_profile_flag_defaults_false_and_parses_opt_in() {
        let default_cli = Cli::try_parse_from(["xiaohu", "nv-profile", "--isolate-dxcache"]).unwrap();
        match default_cli.command {
            super::Command::NvProfile {
                isolate_dxcache,
                allow_existing_profile,
                ..
            } => {
                assert!(isolate_dxcache);
                assert!(!allow_existing_profile);
            }
            _ => panic!("expected NvProfile command"),
        }

        let opted_in = Cli::try_parse_from([
            "xiaohu",
            "nv-profile",
            "--mb",
            "2048",
            "--isolate-dxcache",
            "--allow-existing-profile",
        ])
        .unwrap();
        match opted_in.command {
            super::Command::NvProfile {
                mb,
                isolate_dxcache,
                allow_existing_profile,
                ..
            } => {
                assert_eq!(mb, Some(2048));
                assert!(isolate_dxcache);
                assert!(allow_existing_profile);
            }
            _ => panic!("expected NvProfile command"),
        }

        let conflict = Cli::try_parse_from([
            "xiaohu",
            "nv-profile",
            "--remove",
            "--allow-existing-profile",
        ]);
        assert_eq!(
            conflict.err().unwrap().kind(),
            clap::error::ErrorKind::ArgumentConflict
        );
    }

    #[test]
    fn cli_parses_settings_schema_subcommand() {
        let parsed = Cli::try_parse_from(["victory", "settings-schema"]).unwrap();
        assert!(matches!(parsed.command, super::Command::SettingsSchema));
        let json = xiaohu_hle::settings::menu_schema_json();
        assert!(json.contains("\"version\": 1"));
        assert!(json.contains("\"id\": \"upscaler\""));
        assert!(json.contains("\"id\": \"ray_tracing\""));
    }

    #[test]
    fn ray_tracing_is_asked_for_by_an_on_word_alone() {
        assert!(ray_tracing_asked(Some("1"), None));
        assert!(ray_tracing_asked(None, Some(" On ")));
        assert!(ray_tracing_asked(Some(""), Some("1")), "an empty line leaves it to the other name");
        assert!(ray_tracing_asked(Some("default"), Some("1")));
        assert!(!ray_tracing_asked(Some("0"), Some("1")), "XIAOHU_ goes first");
        assert!(!ray_tracing_asked(Some("auto"), None));
        assert!(!ray_tracing_asked(None, None));
    }

    #[test]
    fn card12_cli_flags_and_env_resolvers() {
        for cmd in ["run", "play"] {
            assert!(Cli::try_parse_from(["xiaohu", cmd, "game.exe", "--card-12gb"]).is_ok());
            assert!(Cli::try_parse_from(["xiaohu", cmd, "game.exe", "--no-card-12gb"]).is_ok());
        }
        assert_eq!(
            super::resolve_card_budget_from_env(|k| (k == "XIAOHU_CARD_BUDGET").then(|| "10400".to_owned())),
            Some(10_400)
        );
        assert_eq!(
            super::resolve_card_budget_from_env(|k| (k == "VICTORY_CARD_BUDGET").then(|| "0".to_owned())),
            None
        );
        assert_eq!(
            super::resolve_run_console_from_env(super::Console::SeriesS, |k| {
                (k == "XIAOHU_CONSOLE").then(|| "series-x".to_owned())
            }),
            super::Console::SeriesX
        );
        assert_eq!(
            super::resolve_run_console_from_env(super::Console::SeriesS, |_| None),
            super::Console::SeriesS
        );
    }

    #[test]
    fn cli_banner_and_window_title_use_root_version() {
        use clap::CommandFactory;

        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(std::path::Path::parent)
            .expect("apps/xiaohu has repository root two levels up");
        let file_ver = std::fs::read_to_string(root.join("VERSION"))
            .expect("root VERSION file must exist");
        let ver = file_ver.trim();
        assert_eq!(xiaohu_core::VERSION, ver);

        let brand = format!("Xiaohu v{ver}");
        let cmd = Cli::command();
        assert_eq!(cmd.get_version(), Some(ver));
        assert!(
            cmd.get_about()
                .map(|s| s.to_string())
                .unwrap_or_default()
                .contains(&brand)
        );
        assert!(super::run::start_banner().starts_with(&brand));
        assert_eq!(xiaohu_gpu::dxgi::window_title(), brand);
        assert!(
            xiaohu_gpu::dxgi::format_window_caption("", 60.0, 16.7, 1200.0, None, None)
                .contains(&brand)
        );
        let schema = xiaohu_hle::settings::menu_schema_json();
        assert!(schema.contains(&format!("# Saved by {brand} F1 settings menu")));
    }

    #[test]
    fn launch_gate_applies_only_to_run_execute_and_play_and_parses_direct() {
        let run_exec = Cli::try_parse_from(["xiaohu", "run", "game.exe", "--execute"]).unwrap();
        assert_eq!(run_exec.command.launch_gate_request(), Some(false));

        let run_exec_direct =
            Cli::try_parse_from(["xiaohu", "run", "game.exe", "--execute", "--direct"]).unwrap();
        assert_eq!(run_exec_direct.command.launch_gate_request(), Some(true));

        let run_dry = Cli::try_parse_from(["xiaohu", "run", "game.exe"]).unwrap();
        assert_eq!(run_dry.command.launch_gate_request(), None);

        let play = Cli::try_parse_from(["xiaohu", "play"]).unwrap();
        assert_eq!(play.command.launch_gate_request(), Some(false));

        let play_direct = Cli::try_parse_from(["xiaohu", "play", "--direct"]).unwrap();
        assert_eq!(play_direct.command.launch_gate_request(), Some(true));

        let non_game_cmds: &[&[&str]] = &[
            &["xiaohu", "translate"],
            &["xiaohu", "preload", "--used"],
            &["xiaohu", "shader-key"],
            &["xiaohu", "inspect", "foo.exe"],
            &["xiaohu", "census"],
            &["xiaohu", "lib-exports", "foo.lib"],
            &["xiaohu", "shader-info"],
            &["xiaohu", "export-common", "--out", "common.txt"],
            &["xiaohu", "export-first-use", "--out", "first-use.txt"],
            &["xiaohu", "export-archive-recipes", "--out", "archive-pipelines.bin"],
            &["xiaohu", "config"],
            &["xiaohu", "settings-schema"],
            &["xiaohu", "zip-logs"],
            &["xiaohu", "import-save", "backup.zip"],
            &["xiaohu", "playthrough", "list"],
            &["xiaohu", "playthrough", "new", "--name=--odd \"name\""],
            &["xiaohu", "playthrough", "choose", "first", "--data-dir", "D:\\data"],
            #[cfg(windows)]
            &["xiaohu", "nv-profile"],
        ];
        for args in non_game_cmds {
            let parsed = Cli::try_parse_from(*args).unwrap_or_else(|e| panic!("failed {args:?}: {e}"));
            assert_eq!(
                parsed.command.launch_gate_request(),
                None,
                "non-game subcommand {args:?} must not be gated"
            );
            assert_eq!(
                crate::launch_gate::decide(
                    parsed.command.launch_gate_request().is_some(),
                    false,
                    None,
                    None,
                    None,
                ),
                crate::launch_gate::LaunchGateDecision::NotGameCommand,
                "non-game subcommand {args:?} must remain unaffected"
            );
        }
    }
}
