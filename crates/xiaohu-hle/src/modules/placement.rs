//! Which of the host's processors the title runs on.
//!
//! The console is uniform: eight cores of one kind with two hardware
//! threads each, seven of them the title's, which are the fourteen
//! processors its masks count. The title places its threads by those
//! numbers with `SetThreadGroupAffinity`, its only placement call (the five
//! recording threads share 8 to 12). On the console that only keeps groups
//! of threads apart; it says nothing about which of a host's cores are the
//! better ones, and a host has kinds: cores with a larger shared cache
//! (dual-CCD AMD Ryzen X3D), or cores of a faster class (Intel 12th–15th gen
//! / Core Ultra hybrid P-cores, compute-tile E-cores, and SoC LP-E cores).
//!
//! Configuration environment variables (Xiaohu `VICTORY_*` aliases supported
//! alongside `XIAOHU_*`):
//! - `XIAOHU_CORES` / `VICTORY_CORES`:
//!   - `fast` (default): binds the title's threads and the layer's frame
//!     threads to the host's better cores ([`better`]), leaving pipeline
//!     compiles, writers, storage, XMA, and host libraries on all of the
//!     process's processors, and drops restrictive console masks. With
//!     `XIAOHU_HYBRID_JOB_ROOM=1` and few fast cores the title's job and
//!     background threads may use the slow ones too (`job_room`).
//!   - `hybrid`: Intel hybrid P-core / compute-tile E-core soft CpuSet
//!     placement (same as `VICTORY_HYBRID_PCORE=1` on hybrid CPUs).
//!   - `title`: translates each console processor `0..13` 1:1 to a distinct
//!     host core of the fastest class (or drops masks if fewer than 14 exist).
//!   - `free`: nothing is bound and console masks are dropped.
//! - `VICTORY_HYBRID_PCORE=1`: on hybrid CPUs (multiple `EfficiencyClass`
//!   tiers, e.g. Core Ultra 9 185H 6P+8E+2LP-E, i7-13700K 8P+8E, i9-14900K
//!   8P+16E, Core Ultra 7 265K 8P+12E), activates soft `SetThreadSelectedCpuSets`
//!   P-core placement for frame/title threads, compute-tile (P+E, never LP-E)
//!   placement for new title threads, and Xbox mask remapping onto primary
//!   P-cores + all compute-tile E-cores (`VICTORY_HYBRID_TITLE_AFFINITY` =
//!   `remap` | `free` | `keep`). No-op override on homogeneous desktop CPUs.
//! - `XIAOHU_HYBRID_WORKERS=1`: on Intel hybrids, default to soft title pools,
//!   use frame placement for deferred translators and background placement
//!   for XMA/APU and storage-cache workers. Explicit core and pool selections take precedence.
//! - `XIAOHU_HYBRID_POOLS` / `VICTORY_HYBRID_POOLS`: opt-in hybrid pool policy
//!   in `Mode::Hybrid` (`legacy` default/off, `pcore-first`, or `soft`):
//!   - `legacy` (default): keeps single-core pins 1:1 and maps multi-core bits
//!     `>= p_core_physical_count` onto compute-tile E-cores.
//!   - `pcore-first`: keeps single-core pins unchanged, places frame-critical
//!     multi-core pools (including `0x1F00` recording workers, `0x00FF` job
//!     workers, and elevated `0x3F00` audio threads) on all P-core logical
//!     processors first (both SMT siblings allowed) and spills onto compute-tile
//!     E-cores only beyond that; low-priority/background multi-core pools prefer
//!     compute-tile E-cores; unpinned title and layer frame threads prefer all
//!     P-core LPs.
//!   - `soft`: replaces restrictive hard affinity masks with soft
//!     `SetThreadSelectedCpuSets` over P+E (P-cores preferred for frame-critical
//!     and single-core pins, compute-tile E-cores preferred for background pools;
//!     LP-E still excluded on 3-tier CPUs).
//!   - `wide`: as `soft`, but the title's pools and unpinned threads may use
//!     P- and compute-tile E-cores alike (selected CPU sets are where a thread
//!     typically runs, so `soft` may hold them to the P-cores).
//! - `VICTORY_TITLE_UNPACK_AFFINITY`: alias for `fast` (`1`/`on`/`true`/`fast`),
//!   `title`, `free`, or `off`/`0` (disables core binding unless overridden).
//! - `VICTORY_X3D_CCD_PIN=1`: ensures dual-CCD Ryzen X3D placement selects
//!   CCD0 (largest L3 cache, or first LLC group when VBS/HVCI reports uniform
//!   L3 cache sizes). The launcher sets it on every PC, so a first group with
//!   fewer processors than the console gives the title is left alone (`always`
//!   takes that one too).
//! - `XIAOHU_PRELOAD_CORES=1` / `VICTORY_PRELOAD_CORES=1` (default OFF): on
//!   native Windows NVIDIA with two unequal L3 domains (dual-CCD X3D), pins
//!   each startup warmup pipeline worker to one physical core (larger L3 first,
//!   then smaller L3) for the duration of each unasked warmup compile and
//!   restores its affinity immediately afterwards.
//! - `XIAOHU_SYMMETRIC_CCD_PIN=0` / `VICTORY_SYMMETRIC_CCD_PIN=0`: kill switch
//!   disabling single-L3 CCD pinning on symmetric multi-CCD CPUs (restores
//!   union placement; ON by default).
//! - `VICTORY_DENORMALS=keep` / `XIAOHU_DENORMALS=keep`: disables x86-64
//!   MXCSR `FTZ|DAZ` (`0x8040`) denormal flushing on title and audio threads
//!   (enabled by default to match console float behavior and avoid 10–100x
//!   denormal stalls on decaying audio/reverb tails).
#![allow(non_snake_case)]
// Title code calls this through its import table, passing pointers the real
// API would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::c_void;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Mutex, Once, OnceLock};

use crate::modules::files::host;
use crate::{HleModule, hle_export};

/// `GROUP_AFFINITY`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GroupAffinity {
    mask: usize,
    group: u16,
    reserved: [u16; 3],
}

/// Processors the console gives a title, numbered from 0.
const CONSOLE_PROCESSORS: usize = 14;

/// One logical processor record parsed from Windows `SYSTEM_CPU_SET_INFORMATION`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuSetEntry {
    pub id: u32,
    pub group: u16,
    pub logical_processor: u8,
    pub core_index: u8,
    pub last_level_cache: u8,
    pub efficiency_class: u8,
}

/// Classified host CPU topology from `GetSystemCpuSetInformation`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CpuTopology {
    /// True when multiple distinct `EfficiencyClass` values exist (Intel
    /// 12th–15th gen / Core Ultra P-cores + E-cores [+ LP-E cores], or hybrid AMD).
    pub is_hybrid: bool,
    /// True on homogeneous CPUs (single `EfficiencyClass`) or empty fallback.
    pub is_non_hybrid: bool,
    /// CpuSet IDs of the highest `EfficiencyClass` (all logical P-core threads).
    /// Empty when `is_non_hybrid`.
    pub p_core_sets: Vec<u32>,
    /// One primary logical processor CpuSet ID per physical P-core (lowest LP
    /// index per `(group, core_index)`). Empty when `is_non_hybrid`.
    pub p_core_primary_sets: Vec<u32>,
    /// CpuSet IDs of the E-core tier (excluding ultra-slow LP-E cores when 3
    /// tiers or a separate SoC-tile LLC exist). Empty when `is_non_hybrid`.
    pub e_core_sets: Vec<u32>,
    /// CpuSet IDs of the lowest LP-E tier (e.g. Meteor Lake SoC-tile cores).
    /// Empty on 2-tier hybrid and non-hybrid CPUs.
    pub lpe_core_sets: Vec<u32>,
    /// Combined P-core + E-core CpuSet IDs (strictly excluding LP-E cores).
    /// Empty when `is_non_hybrid`.
    pub compute_tile_sets: Vec<u32>,
    /// Group-0 logical processor indices for each tier (ordered ascending).
    pub p_core_lps: Vec<u8>,
    pub p_core_primary_lps: Vec<u8>,
    pub e_core_lps: Vec<u8>,
    pub lpe_core_lps: Vec<u8>,
    /// Physical core count in the P tier (on non-hybrid, total physical cores).
    pub p_core_physical_count: usize,
    /// Physical core count in the E tier (0 on non-hybrid).
    pub e_core_physical_count: usize,
    /// Physical core count in the LP-E tier (0 on 2-tier and non-hybrid).
    pub lpe_core_physical_count: usize,
    /// Total logical processors reported.
    pub logical_count: usize,
    /// Distinct `EfficiencyClass` values found, sorted descending (fastest first).
    pub efficiency_classes: Vec<u8>,
}

/// Classified dual-CCD topology for uniform-class multi-LLC CPUs (e.g. Ryzen 9 X3D).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CcdTopology {
    /// True only when `EfficiencyClass` is uniform AND there are >= 2 distinct
    /// group-0 `LastLevelCacheIndex` groups (multi-CCD AMD).
    pub is_dual_ccd: bool,
    /// True when `RelationCache` confirmed asymmetric L3 sizes (e.g. 96 MiB vs 32 MiB).
    pub asymmetric_l3: bool,
    /// Group-0 LP bitmask of CCD0 (larger-L3 / 3D V-Cache LLC group, else first LLC group).
    pub ccd0_mask: u64,
    /// Group-0 LP bitmask of CCD1 (all other LLC groups).
    pub ccd1_mask: u64,
    /// CpuSet IDs on CCD0.
    pub ccd0_sets: Vec<u32>,
    /// One primary logical processor CpuSet ID per physical core on CCD0.
    pub ccd0_primary_sets: Vec<u32>,
    /// CpuSet IDs on CCD1.
    pub ccd1_sets: Vec<u32>,
    /// Total logical processors observed in group 0.
    pub logical_count: usize,
}

/// How `SetThreadGroupAffinity` behaves in hybrid P-core/E-core mode
/// (`VICTORY_HYBRID_TITLE_AFFINITY`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TitleAffinityMode {
    /// Remap Xbox `0..13` masks onto primary physical P-cores + all
    /// compute-tile E-cores, never touching LP-E cores (default).
    Remap,
    /// Drop the title's hard console affinity masks and let Windows schedule freely.
    Free,
    /// Pass the title's original affinity masks straight through unchanged.
    Keep,
}

/// Opt-in multi-core pool remap policy in [`Mode::Hybrid`]
/// (`XIAOHU_HYBRID_POOLS` / `VICTORY_HYBRID_POOLS`, default [`Self::Legacy`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HybridPoolsPolicy {
    /// Default (switch off): existing remap where multi-core bits
    /// `>= p_core_physical_count` map exclusively to compute-tile E-cores.
    Legacy,
    /// Multi-core frame-critical pools get all P-core logical processors first
    /// (both SMT siblings allowed) and spill onto compute-tile E-cores only
    /// when wider than `p_core_lps.len()`; background pools prefer compute-tile
    /// E-cores; single-core pins stay unchanged.
    PcoreFirst,
    /// Soft-placement alternative using `SetThreadSelectedCpuSets` over P+E
    /// (P-cores preferred for frame-critical threads, compute-tile E-cores
    /// preferred for background pools) without restrictive hard masks (LP-E
    /// still excluded on 3-tier CPUs).
    Soft,
    /// [`Self::Soft`] for processors with few fast processors (8P+16E without
    /// halves, 4P+8E): the title's pools and unpinned threads may use P- and
    /// E-cores alike, chosen by Windows; its single-core pins and the layer's
    /// frame threads prefer P-cores; background pools prefer E-cores.
    Wide,
}

/// Functional role of a title thread pool for hybrid P-core / E-core placement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TitlePoolRole {
    /// Single-core pinned thread (`mask.count_ones() <= 1`; the title is seen to ask `1<<13` alone).
    SingleCorePin,
    /// Frame-critical multi-core pool: command-list recording workers (`0x1F00`),
    /// main job/worker pool (`0x00FF`), elevated/normal audio & render pools (`0x3F00`).
    FrameCritical,
    /// Background multi-core pool: low-priority (`priority < 0`) streaming,
    /// movie/Bink decode, I/O, or decompression worker pools.
    Background,
}

/// Soft `SetThreadSelectedCpuSets` preference selected by [`plan_hybrid_affinity`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoftCpuSetTarget {
    /// Leave `SetThreadSelectedCpuSets` unchanged.
    None,
    /// Softly prefer all P-core logical processors (`topo.p_core_sets`).
    PCores,
    /// Softly prefer compute-tile E-core logical processors (`topo.e_core_sets`),
    /// strictly excluding LP-E cores.
    ECores,
    /// Softly prefer compute-tile P+E cores (`topo.compute_tile_sets`), excluding LP-E.
    ComputeTile,
}

/// Planned hard affinity mask and soft CPU-set preference for a title thread in
/// [`Mode::Hybrid`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HybridAffinityPlan {
    /// Hard affinity mask to apply via `SetThreadGroupAffinity` /
    /// `SetThreadAffinityMask`, or `None` to leave hard affinity unrestricted
    /// within the process mask.
    pub hard_mask: Option<usize>,
    /// Soft `SetThreadSelectedCpuSets` preference to apply to the thread.
    pub soft_target: SoftCpuSetTarget,
}

/// Windows SDK `SYSTEM_CPU_SET_INFORMATION` layout (32 bytes on x86-64).
#[repr(C)]
struct RawSystemCpuSetInformation {
    size: u32,
    info_type: i32,
    id: u32,
    group: u16,
    logical_processor_index: u8,
    core_index: u8,
    last_level_cache_index: u8,
    numa_node_index: u8,
    efficiency_class: u8,
    all_flags: u8,
    scheduling_class: u32,
    allocation_tag: u64,
}

const _: () = assert!(size_of::<RawSystemCpuSetInformation>() == 32);

/// `CPU_SET_INFORMATION_TYPE::CpuSetInformation`.
const CPU_SET_INFORMATION: i32 = 0;

type GetSystemCpuSetInformationFn =
    extern "system" fn(*mut u8, u32, *mut u32, *mut c_void, u32) -> i32;
type SetThreadSelectedCpuSetsFn = extern "system" fn(*mut c_void, *const u32, u32) -> i32;

fn get_system_cpu_set_information_fn() -> Option<GetSystemCpuSetInformationFn> {
    static FN: OnceLock<Option<usize>> = OnceLock::new();
    let addr = (*FN.get_or_init(|| {
        crate::host::function("kernel32.dll", "GetSystemCpuSetInformation")
    }))?;
    // SAFETY: `kernel32.dll!GetSystemCpuSetInformation` has this exact ABI.
    Some(unsafe { std::mem::transmute::<usize, GetSystemCpuSetInformationFn>(addr) })
}

fn set_thread_selected_cpu_sets_fn() -> Option<SetThreadSelectedCpuSetsFn> {
    static FN: OnceLock<Option<usize>> = OnceLock::new();
    let addr = (*FN.get_or_init(|| {
        crate::host::function("kernel32.dll", "SetThreadSelectedCpuSets")
    }))?;
    // SAFETY: `kernel32.dll!SetThreadSelectedCpuSets` has this exact ABI.
    Some(unsafe { std::mem::transmute::<usize, SetThreadSelectedCpuSetsFn>(addr) })
}

/// Test switch (process environment only): `<fast>+<slow>`, for example `6+4`,
/// makes a processor with one kind of core look to the placement like one with
/// fast and slow cores.
const SIMULATE_CORES: &str = "XIAOHU_SIMULATE_CORES";

fn parse_simulated_cores(text: &str) -> Option<(usize, usize)> {
    let (fast, slow) = text.split_once('+')?;
    let count = |t: &str| t.trim().parse::<usize>().ok().filter(|n| (1..=32).contains(n));
    Some((count(fast)?, count(slow)?))
}

/// `entries` with the first `fast` cores as the fast kind, halves and all, and
/// each of the next `slow` processors as a slow core of its own; the rest is
/// left out. Two such slow cores share one real core, so with both busy each
/// is slower than a fast one. `None` where the processors are not all of one
/// kind and group, or too few.
fn simulate_core_kinds(entries: &[CpuSetEntry], fast: usize, slow: usize) -> Option<Vec<CpuSetEntry>> {
    let mut sorted = entries.to_vec();
    sorted.sort_by_key(|e| e.logical_processor);
    let class = sorted.first()?.efficiency_class;
    if sorted.iter().any(|e| e.group != 0 || e.efficiency_class != class) {
        return None;
    }
    let mut cores: Vec<u8> = Vec::new();
    for e in &sorted {
        if !cores.contains(&e.core_index) {
            cores.push(e.core_index);
        }
    }
    let fast_cores = cores.get(..fast)?;
    let mut left = slow;
    let mut out = Vec::new();
    for mut e in sorted {
        if fast_cores.contains(&e.core_index) {
            e.efficiency_class = 1;
        } else if left > 0 {
            left -= 1;
            e.efficiency_class = 0;
            e.core_index = e.logical_processor;
        } else {
            continue;
        }
        out.push(e);
    }
    (left == 0).then_some(out)
}

/// The made-up processors of `XIAOHU_SIMULATE_CORES`, if it is set and fits.
fn simulated_cpu_sets() -> Option<&'static [CpuSetEntry]> {
    static SETS: OnceLock<Option<Vec<CpuSetEntry>>> = OnceLock::new();
    SETS.get_or_init(|| {
        let text = std::env::var(SIMULATE_CORES).ok().filter(|t| !t.trim().is_empty())?;
        let made = parse_simulated_cores(&text)
            .and_then(|(fast, slow)| simulate_core_kinds(&host_cpu_sets(), fast, slow));
        if made.is_some() {
            tracing::info!("test: the placement takes this processor for one with {text} fast and slow cores ({SIMULATE_CORES})");
        } else {
            tracing::warn!("{SIMULATE_CORES}: {text:?} does not fit this processor, ignored");
        }
        made
    })
    .as_deref()
}

/// Of each core in `entries`, its efficiency class and its processors.
fn cores_of(entries: &[CpuSetEntry]) -> Vec<(u8, u64)> {
    let mut cores: BTreeMap<u8, (u8, u64)> = BTreeMap::new();
    for e in entries.iter().filter(|e| e.logical_processor < 64) {
        cores.entry(e.core_index).or_insert((e.efficiency_class, 0)).1 |= 1u64 << e.logical_processor;
    }
    cores.into_values().collect()
}

/// The processors Windows describes to the current process, or the made-up
/// ones of `XIAOHU_SIMULATE_CORES`.
pub fn query_system_cpu_sets() -> Vec<CpuSetEntry> {
    simulated_cpu_sets().map_or_else(host_cpu_sets, <[CpuSetEntry]>::to_vec)
}

/// Queries Windows `GetSystemCpuSetInformation` for the current process and
/// returns all `CpuSetInformation` entries.
fn host_cpu_sets() -> Vec<CpuSetEntry> {
    let Some(query) = get_system_cpu_set_information_fn() else {
        return Vec::new();
    };
    let process = host!("kernel32.dll", "GetCurrentProcess": extern "system" fn() -> *mut c_void)();
    let mut bytes = 0u32;
    query(std::ptr::null_mut(), 0, &mut bytes, process, 0);
    if bytes == 0 {
        return Vec::new();
    }
    let mut buffer = vec![0u64; (bytes as usize).div_ceil(8).max(1)];
    if query(buffer.as_mut_ptr().cast(), bytes, &mut bytes, process, 0) == 0 {
        return Vec::new();
    }
    let total = bytes as usize;
    let base = buffer.as_ptr().cast::<u8>();
    let mut out = Vec::new();
    let mut at = 0usize;
    while at + size_of::<RawSystemCpuSetInformation>() <= total {
        // SAFETY: `at + size_of::<RawSystemCpuSetInformation>() <= total` inside `buffer`,
        // read unaligned in case a future Windows build emits non-8-byte record sizes.
        let info = unsafe { base.add(at).cast::<RawSystemCpuSetInformation>().read_unaligned() };
        if info.size == 0 || at + info.size as usize > total {
            break;
        }
        if info.info_type == CPU_SET_INFORMATION {
            out.push(CpuSetEntry {
                id: info.id,
                group: info.group,
                logical_processor: info.logical_processor_index,
                core_index: info.core_index,
                last_level_cache: info.last_level_cache_index,
                efficiency_class: info.efficiency_class,
            });
        }
        at += info.size as usize;
    }
    out
}

fn physical_core_count(entries: &[&CpuSetEntry]) -> usize {
    let cores: BTreeSet<(u16, u8)> = entries.iter().map(|e| (e.group, e.core_index)).collect();
    cores.len()
}

fn primary_per_core(entries: &[&CpuSetEntry]) -> (Vec<u32>, Vec<u8>) {
    let mut by_core: BTreeMap<(u16, u8), &CpuSetEntry> = BTreeMap::new();
    for &entry in entries {
        by_core
            .entry((entry.group, entry.core_index))
            .and_modify(|cur| {
                if entry.logical_processor < cur.logical_processor {
                    *cur = entry;
                }
            })
            .or_insert(entry);
    }
    let mut primaries: Vec<&CpuSetEntry> = by_core.into_values().collect();
    primaries.sort_by_key(|e| (e.group, e.logical_processor, e.id));
    let ids = primaries.iter().map(|e| e.id).collect();
    let lps = primaries
        .iter()
        .filter(|e| e.group == 0)
        .map(|e| e.logical_processor)
        .collect();
    (ids, lps)
}

/// Pure topology classifier operating on parsed `CpuSetEntry` records.
///
/// Classification rules:
/// - Empty or single `EfficiencyClass`: `is_non_hybrid = true`.
/// - 3+ distinct `EfficiencyClass` values (e.g. Intel Core Ultra 9 185H with
///   P=2, E=1, LP-E=0): highest = P-cores, middle = E-cores, lowest = LP-E
///   (strictly excluded from `e_core_sets` and `compute_tile_sets`).
/// - 2 distinct `EfficiencyClass` values:
///   - Highest = P-cores.
///   - If the lower class splits into entries sharing `(group, last_level_cache)`
///     with P-cores AND entries on a disjoint LLC (SoC-tile LP-E cores on OS
///     builds reporting 2 efficiency classes), shared-LLC entries are
///     `e_core_sets` and disjoint-LLC entries are `lpe_core_sets`.
///   - Otherwise (standard 2-tier such as i9-14900K / Core Ultra 7 265K),
///     all lower-class entries are `e_core_sets` and `lpe_core_sets` is empty.
pub fn classify_topology(entries: &[CpuSetEntry]) -> CpuTopology {
    if entries.is_empty() {
        return CpuTopology {
            is_hybrid: false,
            is_non_hybrid: true,
            p_core_sets: Vec::new(),
            p_core_primary_sets: Vec::new(),
            e_core_sets: Vec::new(),
            lpe_core_sets: Vec::new(),
            compute_tile_sets: Vec::new(),
            p_core_lps: Vec::new(),
            p_core_primary_lps: Vec::new(),
            e_core_lps: Vec::new(),
            lpe_core_lps: Vec::new(),
            p_core_physical_count: 0,
            e_core_physical_count: 0,
            lpe_core_physical_count: 0,
            logical_count: 0,
            efficiency_classes: Vec::new(),
        };
    }

    let classes: Vec<u8> = entries
        .iter()
        .map(|e| e.efficiency_class)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .rev()
        .collect();

    let all_refs: Vec<&CpuSetEntry> = entries.iter().collect();
    if classes.len() <= 1 {
        let phys = physical_core_count(&all_refs);
        return CpuTopology {
            is_hybrid: false,
            is_non_hybrid: true,
            p_core_sets: Vec::new(),
            p_core_primary_sets: Vec::new(),
            e_core_sets: Vec::new(),
            lpe_core_sets: Vec::new(),
            compute_tile_sets: Vec::new(),
            p_core_lps: Vec::new(),
            p_core_primary_lps: Vec::new(),
            e_core_lps: Vec::new(),
            lpe_core_lps: Vec::new(),
            p_core_physical_count: phys,
            e_core_physical_count: 0,
            lpe_core_physical_count: 0,
            logical_count: entries.len(),
            efficiency_classes: classes,
        };
    }

    let p_class = classes[0];
    let mut p_entries: Vec<&CpuSetEntry> = entries
        .iter()
        .filter(|e| e.efficiency_class == p_class)
        .collect();
    p_entries.sort_by_key(|e| (e.group, e.logical_processor, e.id));

    let (mut e_entries, mut lpe_entries): (Vec<&CpuSetEntry>, Vec<&CpuSetEntry>) =
        if classes.len() >= 3 {
            let lpe_class = *classes.last().expect("len >= 3");
            let e_list = entries
                .iter()
                .filter(|e| e.efficiency_class < p_class && e.efficiency_class > lpe_class)
                .collect();
            let lpe_list = entries
                .iter()
                .filter(|e| e.efficiency_class == lpe_class)
                .collect();
            (e_list, lpe_list)
        } else {
            let p_llcs: BTreeSet<(u16, u8)> = p_entries
                .iter()
                .map(|e| (e.group, e.last_level_cache))
                .collect();
            let lower: Vec<&CpuSetEntry> = entries
                .iter()
                .filter(|e| e.efficiency_class < p_class)
                .collect();
            let (same_llc, other_llc): (Vec<&CpuSetEntry>, Vec<&CpuSetEntry>) = lower
                .iter()
                .copied()
                .partition(|e| p_llcs.contains(&(e.group, e.last_level_cache)));
            if !same_llc.is_empty() && !other_llc.is_empty() {
                (same_llc, other_llc)
            } else {
                (lower, Vec::new())
            }
        };

    e_entries.sort_by_key(|e| (e.group, e.logical_processor, e.id));
    lpe_entries.sort_by_key(|e| (e.group, e.logical_processor, e.id));

    let p_core_sets: Vec<u32> = p_entries.iter().map(|e| e.id).collect();
    let e_core_sets: Vec<u32> = e_entries.iter().map(|e| e.id).collect();
    let lpe_core_sets: Vec<u32> = lpe_entries.iter().map(|e| e.id).collect();
    let (p_core_primary_sets, p_core_primary_lps) = primary_per_core(&p_entries);

    let mut compute_tile_sets = Vec::with_capacity(p_core_sets.len() + e_core_sets.len());
    compute_tile_sets.extend_from_slice(&p_core_sets);
    compute_tile_sets.extend_from_slice(&e_core_sets);

    let p_core_lps = p_entries
        .iter()
        .filter(|e| e.group == 0)
        .map(|e| e.logical_processor)
        .collect();
    let e_core_lps = e_entries
        .iter()
        .filter(|e| e.group == 0)
        .map(|e| e.logical_processor)
        .collect();
    let lpe_core_lps = lpe_entries
        .iter()
        .filter(|e| e.group == 0)
        .map(|e| e.logical_processor)
        .collect();

    CpuTopology {
        is_hybrid: true,
        is_non_hybrid: false,
        p_core_sets,
        p_core_primary_sets,
        e_core_sets,
        lpe_core_sets,
        compute_tile_sets,
        p_core_lps,
        p_core_primary_lps,
        e_core_lps,
        lpe_core_lps,
        p_core_physical_count: physical_core_count(&p_entries),
        e_core_physical_count: physical_core_count(&e_entries),
        lpe_core_physical_count: physical_core_count(&lpe_entries),
        logical_count: entries.len(),
        efficiency_classes: classes,
    }
}

/// Pure dual-CCD classifier operating on group-0 `CpuSetEntry` records and
/// `RelationCache` L3 `(size_bytes, group0_mask)` records.
pub fn classify_ccd_topology(entries: &[CpuSetEntry], l3_caches: &[(u64, u64)]) -> CcdTopology {
    let g0: Vec<&CpuSetEntry> = entries.iter().filter(|e| e.group == 0).collect();
    let logical_count = g0.len();
    let empty = CcdTopology {
        is_dual_ccd: false,
        asymmetric_l3: false,
        ccd0_mask: 0,
        ccd1_mask: 0,
        ccd0_sets: Vec::new(),
        ccd0_primary_sets: Vec::new(),
        ccd1_sets: Vec::new(),
        logical_count,
    };
    if g0.is_empty() {
        return empty;
    }
    let classes: BTreeSet<u8> = g0.iter().map(|e| e.efficiency_class).collect();
    if classes.len() != 1 {
        // Hybrid CPU (multiple efficiency classes), not a uniform dual-CCD AMD CPU.
        return empty;
    }

    let mut by_llc: BTreeMap<u8, Vec<&CpuSetEntry>> = BTreeMap::new();
    for entry in g0 {
        by_llc.entry(entry.last_level_cache).or_default().push(entry);
    }
    if by_llc.len() < 2 {
        return empty;
    }

    // Match each LLC group against reported L3 cache sizes to pick the larger-L3
    // (3D V-Cache) CCD even if BIOS enumerates it second.
    let mut llc_sizes: Vec<(u8, u64, u64)> = Vec::with_capacity(by_llc.len());
    for (&llc, members) in &by_llc {
        let mask = members
            .iter()
            .filter(|e| e.logical_processor < 64)
            .fold(0u64, |m, e| m | (1u64 << e.logical_processor));
        let size = l3_caches
            .iter()
            .filter(|&&(_, cmask)| cmask & mask != 0)
            .map(|&(sz, _)| sz)
            .max()
            .unwrap_or(0);
        llc_sizes.push((llc, size, mask));
    }
    let min_sz = llc_sizes.iter().map(|x| x.1).min().unwrap_or(0);
    let max_sz = llc_sizes.iter().map(|x| x.1).max().unwrap_or(0);
    let asymmetric_l3 = max_sz > 0 && max_sz != min_sz;

    let ccd0_llc = if asymmetric_l3 {
        llc_sizes
            .iter()
            .find(|x| x.1 == max_sz)
            .map(|x| x.0)
            .unwrap_or(llc_sizes[0].0)
    } else {
        llc_sizes[0].0
    };

    let mut ccd0_entries: Vec<&CpuSetEntry> = by_llc.remove(&ccd0_llc).unwrap_or_default();
    let mut ccd1_entries: Vec<&CpuSetEntry> = by_llc.into_values().flatten().collect();
    ccd0_entries.sort_by_key(|e| (e.logical_processor, e.id));
    ccd1_entries.sort_by_key(|e| (e.logical_processor, e.id));

    let ccd0_mask = ccd0_entries
        .iter()
        .filter(|e| e.logical_processor < 64)
        .fold(0u64, |m, e| m | (1u64 << e.logical_processor));
    let ccd1_mask = ccd1_entries
        .iter()
        .filter(|e| e.logical_processor < 64)
        .fold(0u64, |m, e| m | (1u64 << e.logical_processor));
    let ccd0_sets = ccd0_entries.iter().map(|e| e.id).collect();
    let (ccd0_primary_sets, _) = primary_per_core(&ccd0_entries);
    let ccd1_sets = ccd1_entries.iter().map(|e| e.id).collect();

    CcdTopology {
        is_dual_ccd: true,
        asymmetric_l3,
        ccd0_mask,
        ccd1_mask,
        ccd0_sets,
        ccd0_primary_sets,
        ccd1_sets,
        logical_count,
    }
}

/// Cached host CPU topology.
pub fn topology() -> &'static CpuTopology {
    static TOPO: OnceLock<CpuTopology> = OnceLock::new();
    TOPO.get_or_init(|| classify_topology(&query_system_cpu_sets()))
}

/// Cached dual-CCD topology for uniform-class multi-LLC AMD CPUs.
pub fn ccd_topology() -> &'static CcdTopology {
    static CCD: OnceLock<CcdTopology> = OnceLock::new();
    CCD.get_or_init(|| classify_ccd_topology(&query_system_cpu_sets(), &l3_caches()))
}

/// Opt-in Intel hybrid P-core / E-core switch (`VICTORY_HYBRID_PCORE=1`).
pub fn hybrid_pcore_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("XIAOHU_HYBRID_PCORE")
            .or_else(|| std::env::var_os("VICTORY_HYBRID_PCORE"))
            .is_some_and(|v| v == "1")
    })
}

/// What `XIAOHU_X3D_CCD_PIN` / `VICTORY_X3D_CCD_PIN` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CcdPin {
    /// Unset, `0` or any other value.
    Off,
    /// `1`, which the launcher sets on every PC: the first L3 group, where it
    /// has the console's [`CONSOLE_PROCESSORS`].
    On,
    /// `always`: the first L3 group however small (3 cores of a Ryzen 5 3600).
    Always,
}

fn parse_x3d_ccd_pin(raw: Option<&std::ffi::OsStr>) -> CcdPin {
    match raw.and_then(std::ffi::OsStr::to_str).map(str::trim) {
        Some("1") => CcdPin::On,
        Some(v) if v.eq_ignore_ascii_case("always") => CcdPin::Always,
        _ => CcdPin::Off,
    }
}

fn x3d_ccd_pin() -> CcdPin {
    static PIN: OnceLock<CcdPin> = OnceLock::new();
    *PIN.get_or_init(|| {
        parse_x3d_ccd_pin(
            std::env::var_os("XIAOHU_X3D_CCD_PIN")
                .or_else(|| std::env::var_os("VICTORY_X3D_CCD_PIN"))
                .as_deref(),
        )
    })
}

/// Dual-CCD AMD X3D switch (`XIAOHU_X3D_CCD_PIN=1` / `VICTORY_X3D_CCD_PIN=1`).
pub fn x3d_ccd_pin_enabled() -> bool {
    x3d_ccd_pin() != CcdPin::Off
}

/// Whether `pin` may hold the game to `ccd`'s first L3 group and send the
/// background work to the others. Ryzens before the 5000 series have groups of
/// three or four cores, and twelve-core ones two of six: held to one of those,
/// the game has fewer processors than it keeps busy or than the console gave it.
fn x3d_ccd_pin_fits(pin: CcdPin, ccd: &CcdTopology) -> bool {
    let first = ccd.ccd0_mask.count_ones() as usize;
    ccd.is_dual_ccd
        && match pin {
            CcdPin::Off => false,
            CcdPin::On => first >= CONSOLE_PROCESSORS,
            CcdPin::Always => first > 0,
        }
}

fn parse_symmetric_ccd_pin_enabled(raw: Option<&str>) -> bool {
    match raw.map(str::trim) {
        Some(v)
            if v == "0"
                || v.eq_ignore_ascii_case("false")
                || v.eq_ignore_ascii_case("off")
                || v.eq_ignore_ascii_case("no") =>
        {
            false
        }
        _ => true,
    }
}

/// Whether symmetric multi-CCD CPUs with equal L3 caches pin title/frame
/// threads to one console-sized L3 domain in `Mode::Fast`: ON by default,
/// disabled with `XIAOHU_SYMMETRIC_CCD_PIN=0` or `VICTORY_SYMMETRIC_CCD_PIN=0`
/// to restore union placement.
pub fn symmetric_ccd_pin_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("XIAOHU_SYMMETRIC_CCD_PIN")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("VICTORY_SYMMETRIC_CCD_PIN")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            });
        let on = parse_symmetric_ccd_pin_enabled(raw.as_deref());
        tracing::info!(
            enabled = on,
            "thread placement: symmetric dual-CCD single-L3 pinning \
             (XIAOHU_SYMMETRIC_CCD_PIN=0 / VICTORY_SYMMETRIC_CCD_PIN=0 restores union placement)"
        );
        on
    })
}

/// Minimum number of compute-tile E-core logical processors required before
/// background worker and D3D compile offloading is enabled (prevents starving
/// shader compilation and decompression on tiny E-clusters; SoC LP-E cores are
/// always excluded from `e_core_sets`).
const MIN_OFFLOAD_E_CORES: usize = 4;

fn parse_e_core_offload_enabled(raw: Option<&str>) -> bool {
    match raw.map(str::trim) {
        Some(v)
            if v == "0"
                || v.eq_ignore_ascii_case("false")
                || v.eq_ignore_ascii_case("off")
                || v.eq_ignore_ascii_case("no") =>
        {
            false
        }
        _ => true,
    }
}

/// Whether background worker and D3D shader-compile offloading onto
/// compute-tile E-cores (or CCD1 on dual-CCD X3D) is enabled: ON by default,
/// disabled with `XIAOHU_E_CORE_OFFLOAD=0` or `VICTORY_E_CORE_OFFLOAD=0`.
pub fn e_core_offload_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("XIAOHU_E_CORE_OFFLOAD")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("VICTORY_E_CORE_OFFLOAD")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            });
        parse_e_core_offload_enabled(raw.as_deref())
    })
}

/// Pure selector returning the CPU set IDs used for background worker and
/// runtime compile thread offloading:
/// - Returns `None` when `offload_enabled` is false or `mode == Mode::Free`.
/// - On hybrid CPUs: returns `&topo.e_core_sets` (strictly excluding SoC LP-E
///   cores) ONLY when `topo.e_core_sets.len() >= MIN_OFFLOAD_E_CORES` (4).
/// - On dual-CCD CPUs: returns `&ccd.ccd1_sets` when dual-CCD offload is active
///   (`ccd.asymmetric_l3 || x3d_ccd_pin`).
fn select_background_offload_sets<'a>(
    topo: &'a CpuTopology,
    ccd: &'a CcdTopology,
    mode: Mode,
    x3d_ccd_pin: bool,
    offload_enabled: bool,
) -> Option<&'a [u32]> {
    if !offload_enabled || mode == Mode::Free {
        return None;
    }
    if topo.is_hybrid && topo.e_core_sets.len() >= MIN_OFFLOAD_E_CORES {
        return Some(topo.e_core_sets.as_slice());
    }
    if ccd.is_dual_ccd && !ccd.ccd1_sets.is_empty() && (x3d_ccd_pin || ccd.asymmetric_l3) {
        return Some(ccd.ccd1_sets.as_slice());
    }
    None
}

fn background_offload_sets() -> Option<&'static [u32]> {
    select_background_offload_sets(
        topology(),
        ccd_topology(),
        mode(),
        x3d_ccd_pin_fits(x3d_ccd_pin(), ccd_topology()),
        e_core_offload_enabled(),
    )
}

/// Parses `VICTORY_HYBRID_TITLE_AFFINITY` (`remap` default, `free`, `keep`).
fn parse_title_affinity_mode(raw: Option<&str>) -> TitleAffinityMode {
    match raw.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("free") => TitleAffinityMode::Free,
        Some(v) if v.eq_ignore_ascii_case("keep") => TitleAffinityMode::Keep,
        _ => TitleAffinityMode::Remap,
    }
}

fn title_affinity_mode() -> TitleAffinityMode {
    static MODE: OnceLock<TitleAffinityMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        parse_title_affinity_mode(
            std::env::var("XIAOHU_HYBRID_TITLE_AFFINITY")
                .or_else(|_| std::env::var("VICTORY_HYBRID_TITLE_AFFINITY"))
                .ok()
                .as_deref(),
        )
    })
}

/// Parses `XIAOHU_HYBRID_POOLS` / `VICTORY_HYBRID_POOLS`:
/// - `pcore-first` / `pcore_first` / `pcore` / `1` / `on` / `true` -> [`HybridPoolsPolicy::PcoreFirst`]
/// - `soft` / `cpuset` / `cpusets` -> [`HybridPoolsPolicy::Soft`]
/// - `wide` -> [`HybridPoolsPolicy::Wide`]
/// - unset / empty / `legacy` / `0` / `off` / `false` / unrecognized -> [`HybridPoolsPolicy::Legacy`]
pub fn parse_hybrid_pools_policy(raw: Option<&str>) -> HybridPoolsPolicy {
    let Some(v) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return HybridPoolsPolicy::Legacy;
    };
    if v.eq_ignore_ascii_case("pcore-first")
        || v.eq_ignore_ascii_case("pcore_first")
        || v.eq_ignore_ascii_case("pcore")
        || v == "1"
        || v.eq_ignore_ascii_case("on")
        || v.eq_ignore_ascii_case("true")
    {
        return HybridPoolsPolicy::PcoreFirst;
    }
    if v.eq_ignore_ascii_case("soft")
        || v.eq_ignore_ascii_case("cpuset")
        || v.eq_ignore_ascii_case("cpusets")
    {
        return HybridPoolsPolicy::Soft;
    }
    if v.eq_ignore_ascii_case("wide") {
        return HybridPoolsPolicy::Wide;
    }
    if v.eq_ignore_ascii_case("legacy")
        || v == "0"
        || v.eq_ignore_ascii_case("off")
        || v.eq_ignore_ascii_case("false")
        || v.eq_ignore_ascii_case("no")
    {
        return HybridPoolsPolicy::Legacy;
    }
    tracing::warn!(
        value = v,
        "thread placement: XIAOHU_HYBRID_POOLS unrecognized; legacy is used"
    );
    HybridPoolsPolicy::Legacy
}

/// The preset needs both an Intel CPU and distinct Windows efficiency classes.
fn hybrid_workers_requested() -> bool {
    static ACTIVE: OnceLock<bool> = OnceLock::new();
    *ACTIVE.get_or_init(|| {
        if !xiaohu_gpu::hybrid_workers_requested() || !topology().is_hybrid {
            return false;
        }
        #[cfg(target_arch = "x86_64")]
        {
            let vendor = std::arch::x86_64::__cpuid(0);
            vendor.ebx.to_le_bytes() == *b"Genu"
                && vendor.edx.to_le_bytes() == *b"ineI"
                && vendor.ecx.to_le_bytes() == *b"ntel"
        }
        #[cfg(not(target_arch = "x86_64"))]
        { false }
    })
}

pub(super) fn place_background_worker() {
    if hybrid_workers_requested() && mode() == Mode::Hybrid {
        hint_e_cores();
    }
}

/// [`place_background_worker`] for the decoder of the title's sound effects.
/// It has little to do, but a voice waits for it: with `XIAOHU_XMA_CORES=1`
/// (`VICTORY_XMA_CORES`, off by default) Windows keeps it off the low-power
/// cores of a processor that has some. Only a wish (CPU sets), no binding.
pub(super) fn place_sound_worker() {
    let asked = xiaohu_core::switch::asked_either("XIAOHU_XMA_CORES", "VICTORY_XMA_CORES");
    if asked == Some(true) {
        let placed = sound_worker_sets(topology(), mode())
            .filter(|sets| apply_selected_cpu_sets(current_thread(), sets));
        tracing::info!(
            processors = placed.map_or(0, <[u32]>::len),
            "thread placement: XMA decoder kept off the low-power cores (XIAOHU_XMA_CORES; 0: not needed or refused)"
        );
        if placed.is_some() {
            return;
        }
    }
    place_background_worker();
}

/// The processors [`place_sound_worker`] asks for: all but the low-power
/// ones, where there are such; none where the user wants nothing placed.
fn sound_worker_sets(topo: &CpuTopology, mode: Mode) -> Option<&[u32]> {
    (mode != Mode::Free && !topo.lpe_core_sets.is_empty() && !topo.compute_tile_sets.is_empty())
        .then_some(topo.compute_tile_sets.as_slice())
}

fn worker_pool_policy(raw: Option<&str>, hybrid_workers: bool) -> HybridPoolsPolicy {
    if raw.is_none() && hybrid_workers {
        HybridPoolsPolicy::Soft
    } else {
        parse_hybrid_pools_policy(raw)
    }
}

/// Cached opt-in hybrid pool placement policy (`XIAOHU_HYBRID_POOLS` /
/// `VICTORY_HYBRID_POOLS`, default [`HybridPoolsPolicy::Legacy`]).
pub fn hybrid_pools_policy() -> HybridPoolsPolicy {
    static POLICY: OnceLock<HybridPoolsPolicy> = OnceLock::new();
    *POLICY.get_or_init(|| {
        let raw = std::env::var("XIAOHU_HYBRID_POOLS")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("VICTORY_HYBRID_POOLS")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            });
        worker_pool_policy(raw.as_deref(), hybrid_workers_requested())
    })
}

/// Applies soft `SetThreadSelectedCpuSets` to `thread` (never touches hard
/// affinity masks, so Windows may spill over under load with zero deadlock risk).
fn apply_selected_cpu_sets(thread: *mut c_void, sets: &[u32]) -> bool {
    if sets.is_empty() {
        return false;
    }
    let Some(set_fn) = set_thread_selected_cpu_sets_fn() else {
        return false;
    };
    set_fn(thread, sets.as_ptr(), sets.len() as u32) != 0
}

/// Pure selector for the soft CPU sets applied to layer frame threads in
/// [`Mode::Hybrid`]:
/// - [`HybridPoolsPolicy::Legacy`]: primary physical P-core threads when
///   `p_core_physical_count >= 4`, else all P-core threads.
/// - [`HybridPoolsPolicy::PcoreFirst`] / [`HybridPoolsPolicy::Soft`]: all P-core
///   logical processors (both SMT siblings allowed) so Windows fills idle
///   physical P-cores first, uses P-SMT siblings second, and avoids spilling
///   frame threads onto E-cores under contention.
fn hybrid_frame_thread_sets<'a>(topo: &'a CpuTopology, policy: HybridPoolsPolicy) -> &'a [u32] {
    if policy != HybridPoolsPolicy::Legacy {
        return topo.p_core_sets.as_slice();
    }
    if topo.p_core_physical_count >= 4 && !topo.p_core_primary_sets.is_empty() {
        topo.p_core_primary_sets.as_slice()
    } else {
        topo.p_core_sets.as_slice()
    }
}

/// `XIAOHU_HYBRID_FRAME_ROOM` (alias `VICTORY_HYBRID_FRAME_ROOM`, default off
/// until a player with such a processor has tried it): under
/// [`HybridPoolsPolicy::Legacy`] the layer's frame threads prefer every P-core
/// processor. Without it they prefer the first halves, to which the title's
/// job pool (`0x00FF`) is bound, while the second halves have little to do.
fn frame_room() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::on_either("XIAOHU_HYBRID_FRAME_ROOM", "VICTORY_HYBRID_FRAME_ROOM"))
}

/// `XIAOHU_TEX_WORKER_ROOM` (alias `VICTORY_TEX_WORKER_ROOM`, default off until
/// a player with such a processor has tried it): the texture workers may run on
/// every core but the low-power ones. Without it they stand where the layer's
/// frame threads do, for the submission can wait for one; but they run below
/// normal priority, so while the fast cores (or the bound die) are full they
/// wait there although other cores may be idle.
fn texture_room() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::on_either("XIAOHU_TEX_WORKER_ROOM", "VICTORY_TEX_WORKER_ROOM"))
}

/// The processors a texture worker asks for with [`texture_room`]: fast and
/// slow cores alike, never low-power ones. `None`: any.
fn texture_room_sets(topo: &CpuTopology) -> Option<&[u32]> {
    (topo.is_hybrid && !topo.compute_tile_sets.is_empty()).then_some(topo.compute_tile_sets.as_slice())
}

/// [`hybrid_frame_thread_sets`], or every P-core processor with `room`.
fn frame_sets_with_room<'a>(topo: &'a CpuTopology, policy: HybridPoolsPolicy, room: bool) -> &'a [u32] {
    if room { topo.p_core_sets.as_slice() } else { hybrid_frame_thread_sets(topo, policy) }
}

/// Pure selector for the soft CPU sets applied to newly created title threads in
/// [`CreateThread`] under [`Mode::Hybrid`]:
/// - [`HybridPoolsPolicy::Legacy`] / [`HybridPoolsPolicy::Wide`]: `compute_tile_sets`
///   (P+E equally eligible).
/// - [`HybridPoolsPolicy::PcoreFirst`] / [`HybridPoolsPolicy::Soft`]: `p_core_sets`
///   (P-cores preferred, soft spillover to E-cores allowed, avoiding `WaitOnAddress`
///   wakes onto E-cores when P-cores are free).
fn hybrid_create_thread_sets<'a>(topo: &'a CpuTopology, policy: HybridPoolsPolicy) -> &'a [u32] {
    if !matches!(policy, HybridPoolsPolicy::Legacy | HybridPoolsPolicy::Wide)
        && !topo.p_core_sets.is_empty()
    {
        topo.p_core_sets.as_slice()
    } else {
        topo.compute_tile_sets.as_slice()
    }
}

fn apply_soft_cpu_set_target(
    thread: *mut c_void,
    topo: &CpuTopology,
    target: SoftCpuSetTarget,
) -> bool {
    let sets = match target {
        SoftCpuSetTarget::None => return false,
        SoftCpuSetTarget::PCores => topo.p_core_sets.as_slice(),
        SoftCpuSetTarget::ECores => topo.e_core_sets.as_slice(),
        SoftCpuSetTarget::ComputeTile => topo.compute_tile_sets.as_slice(),
    };
    apply_selected_cpu_sets(thread, sets)
}

/// Softly prefers P-cores on the calling thread when hybrid mode is active.
pub fn prefer_p_cores() -> bool {
    if mode() != Mode::Hybrid {
        return false;
    }
    let topo = topology();
    topo.is_hybrid && apply_selected_cpu_sets(current_thread(), &topo.p_core_sets)
}

/// Softly prefers P-cores on the calling submit/frame thread when hybrid mode
/// is active (primary physical P-cores in legacy policy, all P-core LPs under
/// `XIAOHU_HYBRID_POOLS=pcore-first|soft`).
pub fn prefer_submit_p_cores() -> bool {
    if mode() != Mode::Hybrid {
        return false;
    }
    let topo = topology();
    if !topo.is_hybrid {
        return false;
    }
    let target = frame_sets_with_room(topo, hybrid_pools_policy(), frame_room());
    apply_selected_cpu_sets(current_thread(), target)
}

/// Softly hints background / shader-compile / sweep / I/O threads onto
/// compute-tile E-cores (strictly excluding SoC LP-E cores, and gated on
/// `e_core_sets.len() >= 4`) on hybrid CPUs, or CCD1 on dual-CCD X3D CPUs,
/// unless opted out via `XIAOHU_E_CORE_OFFLOAD=0` / `VICTORY_E_CORE_OFFLOAD=0`.
pub fn hint_e_cores() -> bool {
    let Some(sets) = background_offload_sets() else {
        return false;
    };
    apply_selected_cpu_sets(current_thread(), sets)
}

/// Process-wide background worker placement callback registered with
/// `xiaohu_core::threads::set_background_hint`.
fn hint_background_worker() {
    let _ = hint_e_cores();
}

/// Thread IDs of registered title and frame threads that the runtime compile
/// watcher must never steer onto background offload cores.
static PROTECTED_TIDS: Mutex<ProtectedTids> = Mutex::new(ProtectedTids { tids: BTreeMap::new(), registered: 0 });

/// The protected threads, each with the number of its registration.
struct ProtectedTids {
    tids: BTreeMap<u32, u64>,
    registered: u64,
}

impl ProtectedTids {
    fn register(&mut self, tid: u32) {
        self.registered += 1;
        self.tids.insert(tid, self.registered);
    }

    /// Forgets the threads that have ended: Windows gives their ids to new
    /// ones, a driver's compile thread among them. `live` is a list of the
    /// process's threads taken after `before` registrations; a thread
    /// registered since may be missing in it and stays.
    fn forget_ended(&mut self, live: &BTreeSet<u32>, before: u64) {
        if !live.is_empty() {
            self.tids.retain(|tid, registration| *registration > before || live.contains(tid));
        }
    }
}

fn protected_tids() -> std::sync::MutexGuard<'static, ProtectedTids> {
    PROTECTED_TIDS.lock().unwrap_or_else(|e| e.into_inner())
}

fn register_protected_tid(tid: u32) {
    if tid != 0 {
        protected_tids().register(tid);
    }
}

fn is_protected_tid(tid: u32) -> bool {
    protected_tids().tids.contains_key(&tid)
}

fn current_thread_id() -> u32 {
    host!("kernel32.dll", "GetCurrentThreadId": extern "system" fn() -> u32)()
}

fn thread_id_of(thread: *mut c_void) -> u32 {
    if thread.is_null() {
        return 0;
    }
    host!("kernel32.dll", "GetThreadId": extern "system" fn(*mut c_void) -> u32)(thread)
}

/// Windows SDK `THREADENTRY32` layout (`tlhelp32.h`, 28 bytes).
#[repr(C)]
#[derive(Default)]
struct RawThreadEntry32 {
    dw_size: u32,
    cnt_usage: u32,
    th32_thread_id: u32,
    th32_owner_process_id: u32,
    tp_base_pri: i32,
    tp_delta_pri: i32,
    dw_flags: u32,
}

const _: () = assert!(size_of::<RawThreadEntry32>() == 28);

type CreateToolhelp32SnapshotFn = extern "system" fn(u32, u32) -> *mut c_void;
type Thread32WalkFn = extern "system" fn(*mut c_void, *mut RawThreadEntry32) -> i32;
type OpenThreadFn = extern "system" fn(u32, i32, u32) -> *mut c_void;
type CloseHandleFn = extern "system" fn(*mut c_void) -> i32;
type GetThreadPriorityFn = extern "system" fn(*mut c_void) -> i32;
type GetThreadDescriptionFn = extern "system" fn(*mut c_void, *mut *mut u16) -> i32;
type LocalFreeFn = extern "system" fn(*mut c_void) -> *mut c_void;
type NtQueryInformationThreadFn =
    extern "system" fn(*mut c_void, u32, *mut c_void, u32, *mut u32) -> i32;
type GetModuleHandleExWFn = extern "system" fn(u32, *const c_void, *mut *mut c_void) -> i32;
type GetModuleFileNameWFn = extern "system" fn(*mut c_void, *mut u16, u32) -> u32;

fn resolve_opt_fn<T: Copy>(cache: &'static OnceLock<Option<usize>>, dll: &str, name: &str) -> Option<T> {
    const { assert!(size_of::<T>() == size_of::<usize>()) };
    let addr = (*cache.get_or_init(|| crate::host::function(dll, name)))?;
    // SAFETY: size matches pointer width and caller matches the exact Windows ABI signature of `dll!name`.
    Some(unsafe { std::mem::transmute_copy::<usize, T>(&addr) })
}

fn create_toolhelp32_snapshot_fn() -> Option<CreateToolhelp32SnapshotFn> {
    static FN: OnceLock<Option<usize>> = OnceLock::new();
    resolve_opt_fn(&FN, "kernel32.dll", "CreateToolhelp32Snapshot")
}

fn thread32_first_fn() -> Option<Thread32WalkFn> {
    static FN: OnceLock<Option<usize>> = OnceLock::new();
    resolve_opt_fn(&FN, "kernel32.dll", "Thread32First")
}

fn thread32_next_fn() -> Option<Thread32WalkFn> {
    static FN: OnceLock<Option<usize>> = OnceLock::new();
    resolve_opt_fn(&FN, "kernel32.dll", "Thread32Next")
}

fn open_thread_fn() -> Option<OpenThreadFn> {
    static FN: OnceLock<Option<usize>> = OnceLock::new();
    resolve_opt_fn(&FN, "kernel32.dll", "OpenThread")
}

fn close_handle_fn() -> Option<CloseHandleFn> {
    static FN: OnceLock<Option<usize>> = OnceLock::new();
    resolve_opt_fn(&FN, "kernel32.dll", "CloseHandle")
}

fn get_thread_priority_fn() -> Option<GetThreadPriorityFn> {
    static FN: OnceLock<Option<usize>> = OnceLock::new();
    resolve_opt_fn(&FN, "kernel32.dll", "GetThreadPriority")
}

fn get_thread_description_fn() -> Option<GetThreadDescriptionFn> {
    static FN: OnceLock<Option<usize>> = OnceLock::new();
    resolve_opt_fn(&FN, "kernel32.dll", "GetThreadDescription")
}

fn local_free_fn() -> Option<LocalFreeFn> {
    static FN: OnceLock<Option<usize>> = OnceLock::new();
    resolve_opt_fn(&FN, "kernel32.dll", "LocalFree")
}

fn nt_query_information_thread_fn() -> Option<NtQueryInformationThreadFn> {
    static FN: OnceLock<Option<usize>> = OnceLock::new();
    resolve_opt_fn(&FN, "ntdll.dll", "NtQueryInformationThread")
}

fn get_module_handle_ex_w_fn() -> Option<GetModuleHandleExWFn> {
    static FN: OnceLock<Option<usize>> = OnceLock::new();
    resolve_opt_fn(&FN, "kernel32.dll", "GetModuleHandleExW")
}

fn get_module_file_name_w_fn() -> Option<GetModuleFileNameWFn> {
    static FN: OnceLock<Option<usize>> = OnceLock::new();
    resolve_opt_fn(&FN, "kernel32.dll", "GetModuleFileNameW")
}

/// D3D12 runtime and GPU driver DLLs whose normal/low-priority background
/// shader-compile threads can be softly steered to compute-tile E-cores.
const RUNTIME_COMPILE_MODULES: [&str; 4] = [
    "d3d12core.dll",
    "nvwgf2umx.dll",
    "atidxx64.dll",
    "igd12umd64.dll",
];

fn is_protected_thread_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("xiaohu-")
        || lower.contains("audio")
        || lower.contains("wasapi")
        || lower.contains("present")
        || lower.contains("render")
        || lower.contains("submit")
        || lower.contains("flip")
}

fn is_d3d_background_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("d3d") && lower.contains("background")
}

fn is_runtime_compile_module(module_basename: &str) -> bool {
    RUNTIME_COMPILE_MODULES
        .iter()
        .any(|m| module_basename.eq_ignore_ascii_case(m))
}

/// Pure classifier deciding whether a non-title process thread should be
/// softly steered onto background offload CPU sets (compute-tile E-cores or
/// CCD1). Elevated-priority threads (`> 0`, including audio `TIME_CRITICAL`
/// and present/flip threads) and named audio/present/render/layer threads are
/// always left untouched.
fn should_offload_runtime_thread(
    description: Option<&str>,
    start_module: Option<&str>,
    priority: i32,
) -> bool {
    const THREAD_PRIORITY_ERROR_RETURN: i32 = i32::MAX;
    if priority == THREAD_PRIORITY_ERROR_RETURN || priority > 0 {
        return false;
    }
    if let Some(desc) = description.map(str::trim).filter(|s| !s.is_empty()) {
        if is_d3d_background_name(desc) {
            return true;
        }
        if is_protected_thread_name(desc) {
            return false;
        }
    }
    start_module.is_some_and(is_runtime_compile_module)
}

fn thread_description(thread: *mut c_void) -> Option<String> {
    let get = get_thread_description_fn()?;
    let free = local_free_fn()?;
    let mut wide: *mut u16 = std::ptr::null_mut();
    let hr = get(thread, &mut wide);
    if hr < 0 || wide.is_null() {
        return None;
    }
    // SAFETY: `GetThreadDescription` returns a NUL-terminated UTF-16 string
    // allocated via `LocalAlloc` when `SUCCEEDED(hr)` and non-null.
    let text = unsafe {
        let mut len = 0usize;
        while *wide.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(wide, len))
    };
    free(wide.cast());
    Some(text)
}

fn thread_start_module_basename(thread: *mut c_void) -> Option<String> {
    const THREAD_QUERY_SET_WIN32_START_ADDRESS: u32 = 9;
    const GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT: u32 = 0x0000_0002;
    const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 0x0000_0004;

    let query = nt_query_information_thread_fn()?;
    let get_mod = get_module_handle_ex_w_fn()?;
    let get_name = get_module_file_name_w_fn()?;

    let mut start_addr: usize = 0;
    let status = query(
        thread,
        THREAD_QUERY_SET_WIN32_START_ADDRESS,
        (&raw mut start_addr).cast(),
        size_of::<usize>() as u32,
        std::ptr::null_mut(),
    );
    if status < 0 || start_addr == 0 {
        return None;
    }
    let mut module: *mut c_void = std::ptr::null_mut();
    if get_mod(
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        start_addr as *const c_void,
        &mut module,
    ) == 0
        || module.is_null()
    {
        return None;
    }
    let mut buf = [0u16; 512];
    let len = get_name(module, buf.as_mut_ptr(), buf.len() as u32) as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    let full = String::from_utf16_lossy(&buf[..len]);
    full.rsplit(['\\', '/']).next().map(str::to_owned)
}

/// Scans the current process's threads via `CreateToolhelp32Snapshot` and
/// softly steers newly created D3D/driver background shader-compile threads
/// onto `sets` via `SetThreadSelectedCpuSets` (never hard affinity).
fn sweep_runtime_compile_threads(
    steered: &mut BTreeSet<u32>,
    ignored: &mut BTreeSet<u32>,
    pending: &mut BTreeSet<u32>,
    self_tid: u32,
    sets: &[u32],
) -> usize {
    const TH32CS_SNAPTHREAD: u32 = 0x0000_0004;
    const THREAD_QUERY_INFORMATION: u32 = 0x0040;
    const THREAD_QUERY_LIMITED_INFORMATION: u32 = 0x0800;
    const THREAD_SET_LIMITED_INFORMATION: u32 = 0x0400;

    let (Some(snap_fn), Some(first_fn), Some(next_fn), Some(open_fn), Some(close_fn), Some(prio_fn)) = (
        create_toolhelp32_snapshot_fn(),
        thread32_first_fn(),
        thread32_next_fn(),
        open_thread_fn(),
        close_handle_fn(),
        get_thread_priority_fn(),
    ) else {
        return 0;
    };

    let own_pid = host!("kernel32.dll", "GetCurrentProcessId": extern "system" fn() -> u32)();
    let registered = protected_tids().registered;
    let snapshot = snap_fn(TH32CS_SNAPTHREAD, 0);
    let invalid = (-1isize) as *mut c_void;
    if snapshot.is_null() || snapshot == invalid {
        return 0;
    }

    let mut entry = RawThreadEntry32 {
        dw_size: size_of::<RawThreadEntry32>() as u32,
        ..Default::default()
    };
    let mut live_tids = BTreeSet::new();
    let mut newly_steered = 0usize;

    let mut more = first_fn(snapshot, &mut entry) != 0;
    while more {
        if entry.th32_owner_process_id == own_pid {
            let tid = entry.th32_thread_id;
            live_tids.insert(tid);
            if tid != self_tid
                && !steered.contains(&tid)
                && !ignored.contains(&tid)
                && !is_protected_tid(tid)
            {
                let mut thread =
                    open_fn(THREAD_QUERY_INFORMATION | THREAD_SET_LIMITED_INFORMATION, 0, tid);
                if thread.is_null() {
                    thread = open_fn(
                        THREAD_QUERY_LIMITED_INFORMATION | THREAD_SET_LIMITED_INFORMATION,
                        0,
                        tid,
                    );
                }
                if !thread.is_null() {
                    let prio = prio_fn(thread);
                    let desc = thread_description(thread);
                    let module = thread_start_module_basename(thread);
                    if should_offload_runtime_thread(desc.as_deref(), module.as_deref(), prio) {
                        if apply_selected_cpu_sets(thread, sets) {
                            steered.insert(tid);
                            pending.remove(&tid);
                            newly_steered += 1;
                        }
                    } else {
                        let unnamed = desc.as_deref().is_none_or(|s| s.trim().is_empty());
                        let system_pool = module.as_deref().is_some_and(|m| {
                            m.eq_ignore_ascii_case("ntdll.dll")
                                || m.eq_ignore_ascii_case("kernel32.dll")
                        });
                        // Give unnamed OS threadpool workers one extra 2s tick
                        // in case D3D sets their thread description right after
                        // creation, then stop inspecting them.
                        if unnamed && system_pool && prio <= 0 && pending.insert(tid) {
                            // Re-check once on the next tick.
                        } else {
                            pending.remove(&tid);
                            ignored.insert(tid);
                        }
                    }
                    close_fn(thread);
                }
            }
        }
        entry.dw_size = size_of::<RawThreadEntry32>() as u32;
        more = next_fn(snapshot, &mut entry) != 0;
    }
    close_fn(snapshot);

    // Prune exited threads so caches stay bounded and recycled TIDs are re-evaluated.
    steered.retain(|tid| live_tids.contains(tid));
    ignored.retain(|tid| live_tids.contains(tid));
    pending.retain(|tid| live_tids.contains(tid));
    protected_tids().forget_ended(&live_tids, registered);

    newly_steered
}

/// Spawns the low-overhead 2-second `xiaohu-cores` daemon thread to softly
/// steer D3D/driver background shader-compile threads onto `sets`.
fn spawn_runtime_compile_watcher(sets: &'static [u32]) {
    let spawned = std::thread::Builder::new()
        .name("xiaohu-cores".to_owned())
        .spawn(move || {
            hint_background_worker();
            let self_tid = current_thread_id();
            let mut steered = BTreeSet::new();
            let mut ignored = BTreeSet::new();
            let mut pending = BTreeSet::new();
            loop {
                let newly = sweep_runtime_compile_threads(
                    &mut steered,
                    &mut ignored,
                    &mut pending,
                    self_tid,
                    sets,
                );
                if newly > 0 {
                    tracing::info!(
                        newly_steered = newly,
                        active_steered = steered.len(),
                        offload_cores = sets.len(),
                        "thread placement: softly steered D3D/driver background compile threads onto offload cores"
                    );
                }
                std::thread::sleep(std::time::Duration::from_secs(2));
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "thread placement: failed to spawn xiaohu-cores watcher");
    }
}

/// Where `XIAOHU_DRIVER_BG` / `VICTORY_DRIVER_BG` puts the D3D runtime's
/// "D3D Background Thread N" threads (made by the D3D12 runtime for the GPU
/// driver's background shader work; on NVIDIA they run the driver's shader
/// compiler at idle priority even while no new pipeline is made).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DriverBg {
    /// Left as the runtime made them (default).
    Off,
    /// A quarter of the cores (whole ones, the highest, at least one), so that a
    /// long job of the title does not share its core with them; on Intel hybrids
    /// the compute-tile E-cores.
    Quarter,
    /// The highest logical processor of the process's processors.
    LastCpu,
    /// Every logical processor of the core that holds the highest one.
    LastCore,
    /// Intel hybrid: the compute-tile E-cores (never SoC LP-E cores);
    /// elsewhere as [`DriverBg::LastCore`].
    ECores,
    /// The given group-0 processors (within the process's).
    Mask(u64),
    /// No placement; idle thread priority only.
    Idle,
}

const DRIVER_BG_WORDS: &str = "off, quarter, last-cpu, last-core, ecores, idle, or a hex mask such as 0x80";

/// Parses `XIAOHU_DRIVER_BG`; `Err` holds a value that is none of the words.
fn parse_driver_bg(raw: Option<&str>) -> Result<DriverBg, String> {
    let Some(said) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(DriverBg::Off);
    };
    let lower = said.to_ascii_lowercase();
    let word = match lower.as_str() {
        "off" | "0" | "false" | "no" => Some(DriverBg::Off),
        "quarter" => Some(DriverBg::Quarter),
        "last-cpu" | "lastcpu" | "last_cpu" => Some(DriverBg::LastCpu),
        "last-core" | "lastcore" | "last_core" => Some(DriverBg::LastCore),
        "ecores" | "e-cores" | "ecore" | "e_cores" => Some(DriverBg::ECores),
        "idle" => Some(DriverBg::Idle),
        _ => None,
    };
    if let Some(word) = word {
        return Ok(word);
    }
    let digits = lower.strip_prefix("0x").unwrap_or(&lower);
    match u64::from_str_radix(digits, 16) {
        Ok(0) => Ok(DriverBg::Off),
        Ok(mask) => Ok(DriverBg::Mask(mask)),
        Err(_) => Err(said.to_owned()),
    }
}

fn driver_bg() -> DriverBg {
    static MODE: OnceLock<DriverBg> = OnceLock::new();
    *MODE.get_or_init(|| {
        let raw = std::env::var("XIAOHU_DRIVER_BG")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| std::env::var("VICTORY_DRIVER_BG").ok());
        parse_driver_bg(raw.as_deref()).unwrap_or_else(|value| {
            tracing::warn!("XIAOHU_DRIVER_BG: {value:?} is none of {DRIVER_BG_WORDS}; read as off");
            DriverBg::Off
        })
    })
}

/// The group-0 logical processors the driver's background threads are bound
/// to under `wanted`, inside `allowed` (the process's processors), given the
/// host's CPU sets. `None`: leave their masks alone (off, idle, a mask with no
/// processor of the process's, or nothing narrower than `allowed`). Never
/// returns an empty mask, so the threads always keep a processor.
fn driver_bg_mask(wanted: DriverBg, allowed: u64, cpus: &[CpuSetEntry]) -> Option<u64> {
    if allowed == 0 {
        return None;
    }
    let last_cpu = 1u64 << (63 - allowed.leading_zeros());
    let last_core = || {
        let top = 63 - allowed.leading_zeros();
        let group0 = || cpus.iter().filter(|c| c.group == 0 && u32::from(c.logical_processor) < 64);
        let Some(core) = group0()
            .find(|c| u32::from(c.logical_processor) == top)
            .map(|c| c.core_index)
        else {
            return last_cpu;
        };
        let mask = group0()
            .filter(|c| c.core_index == core)
            .fold(0u64, |m, c| m | (1u64 << c.logical_processor))
            & allowed;
        if mask == 0 { last_cpu } else { mask }
    };
    let e_cores = || {
        let topo = classify_topology(cpus);
        if topo.is_hybrid {
            lp_mask(&topo.e_core_lps) as u64 & allowed
        } else {
            0
        }
    };
    let quarter = || {
        let mut by_core: BTreeMap<u8, u64> = BTreeMap::new();
        for c in cpus.iter().filter(|c| c.group == 0 && c.logical_processor < 64) {
            *by_core.entry(c.core_index).or_default() |= (1u64 << c.logical_processor) & allowed;
        }
        let mut cores: Vec<u64> = by_core.into_values().filter(|&m| m != 0).collect();
        // The core with the highest processor first.
        cores.sort_unstable_by(|a, b| b.cmp(a));
        let mask = cores.iter().take((cores.len() / 4).max(1)).fold(0u64, |m, &core| m | core);
        if mask == 0 { last_cpu } else { mask }
    };
    let mask = match wanted {
        DriverBg::Off | DriverBg::Idle => return None,
        DriverBg::Quarter => match e_cores() {
            0 => quarter(),
            e => e,
        },
        DriverBg::LastCpu => last_cpu,
        DriverBg::LastCore => last_core(),
        DriverBg::ECores => match e_cores() {
            0 => last_core(),
            e => e,
        },
        DriverBg::Mask(m) => m & allowed,
    };
    (mask != 0 && mask != allowed).then_some(mask)
}

/// Whether a thread description is one of the D3D runtime's background
/// threads ("D3D Background Thread 0", ...).
fn is_driver_bg_thread_name(name: &str) -> bool {
    const PREFIX: &str = "d3d background thread";
    let name = name.trim();
    name.len() >= PREFIX.len()
        && name.is_char_boundary(PREFIX.len())
        && name[..PREFIX.len()].eq_ignore_ascii_case(PREFIX)
}

/// `THREAD_BASIC_INFORMATION` (ntddk): only the affinity is read.
#[repr(C)]
#[allow(dead_code)]
struct ThreadBasicInfo {
    exit_status: i32,
    teb: *const c_void,
    client_id: [usize; 2],
    affinity: usize,
    priority: i32,
    base_priority: i32,
}

/// A thread's current affinity mask.
fn thread_affinity(thread: *mut c_void) -> Option<usize> {
    const THREAD_BASIC_INFORMATION: u32 = 0;
    let query = nt_query_information_thread_fn()?;
    let mut info = ThreadBasicInfo {
        exit_status: 0,
        teb: std::ptr::null(),
        client_id: [0; 2],
        affinity: 0,
        priority: 0,
        base_priority: 0,
    };
    let status = query(
        thread,
        THREAD_BASIC_INFORMATION,
        (&raw mut info).cast(),
        size_of::<ThreadBasicInfo>() as u32,
        std::ptr::null_mut(),
    );
    (status >= 0).then_some(info.affinity)
}

/// The driver-background watcher's state between passes.
#[derive(Default)]
struct DriverBgWatch {
    /// Matched threads: id -> open handle (held, so the id is not reused).
    matched: BTreeMap<u32, usize>,
    /// Threads with another name, or unnamed after a few passes.
    ignored: BTreeSet<u32>,
    /// Unnamed threads: passes seen so far (the runtime may name a thread
    /// just after it starts).
    unnamed: BTreeMap<u32, u8>,
    /// What the last info line said: (threads, mask).
    said: Option<(usize, Option<u64>)>,
    /// Re-binds since the last info line (a process-affinity change resets
    /// every thread's mask).
    rebound: usize,
    failed_once: bool,
}

/// One pass: finds new "D3D Background Thread" threads of this process and
/// gives each matched thread `target` (and idle priority under `idle`),
/// touching only threads whose mask differs.
fn driver_bg_pass(watch: &mut DriverBgWatch, self_tid: u32, target: Option<u64>, idle: bool) {
    const TH32CS_SNAPTHREAD: u32 = 0x0000_0004;
    const THREAD_SET_INFORMATION: u32 = 0x0020;
    const THREAD_QUERY_INFORMATION: u32 = 0x0040;
    const THREAD_PRIORITY_IDLE: i32 = -15;
    const UNNAMED_PASSES: u8 = 3;

    let (Some(snap_fn), Some(first_fn), Some(next_fn), Some(open_fn), Some(close_fn), Some(prio_fn)) = (
        create_toolhelp32_snapshot_fn(),
        thread32_first_fn(),
        thread32_next_fn(),
        open_thread_fn(),
        close_handle_fn(),
        get_thread_priority_fn(),
    ) else {
        return;
    };
    let own_pid = host!("kernel32.dll", "GetCurrentProcessId": extern "system" fn() -> u32)();
    let registered = protected_tids().registered;
    let snapshot = snap_fn(TH32CS_SNAPTHREAD, 0);
    if snapshot.is_null() || snapshot == (-1isize) as *mut c_void {
        return;
    }
    let mut entry = RawThreadEntry32 {
        dw_size: size_of::<RawThreadEntry32>() as u32,
        ..Default::default()
    };
    let mut live = BTreeSet::new();
    let mut more = first_fn(snapshot, &mut entry) != 0;
    while more {
        let tid = entry.th32_thread_id;
        if entry.th32_owner_process_id == own_pid
            && live.insert(tid)
            && tid != self_tid
            && !watch.matched.contains_key(&tid)
            && !watch.ignored.contains(&tid)
            && !is_protected_tid(tid)
        {
            let thread = open_fn(THREAD_SET_INFORMATION | THREAD_QUERY_INFORMATION, 0, tid);
            if thread.is_null() {
                watch.ignored.insert(tid);
            } else {
                match thread_description(thread).filter(|d| !d.trim().is_empty()) {
                    Some(name) if is_driver_bg_thread_name(&name) => {
                        watch.unnamed.remove(&tid);
                        // Kept open while the thread lives.
                        watch.matched.insert(tid, thread as usize);
                    }
                    Some(_) => {
                        watch.unnamed.remove(&tid);
                        watch.ignored.insert(tid);
                        close_fn(thread);
                    }
                    None => {
                        let seen = watch.unnamed.entry(tid).or_insert(0);
                        *seen += 1;
                        if *seen >= UNNAMED_PASSES {
                            watch.unnamed.remove(&tid);
                            watch.ignored.insert(tid);
                        }
                        close_fn(thread);
                    }
                }
            }
        }
        entry.dw_size = size_of::<RawThreadEntry32>() as u32;
        more = next_fn(snapshot, &mut entry) != 0;
    }
    close_fn(snapshot);

    // Exited threads: their handles closed, their ids forgotten.
    watch.matched.retain(|tid, handle| {
        let keep = live.contains(tid);
        if !keep {
            close_fn(*handle as *mut c_void);
        }
        keep
    });
    watch.ignored.retain(|tid| live.contains(tid));
    watch.unnamed.retain(|tid, _| live.contains(tid));
    protected_tids().forget_ended(&live, registered);

    let set_affinity =
        host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize);
    let set_priority = host!("kernel32.dll", "SetThreadPriority": extern "system" fn(*mut c_void, i32) -> i32);
    let mut rebound = 0usize;
    let mut failed = 0usize;
    for &handle in watch.matched.values() {
        let thread = handle as *mut c_void;
        if let Some(mask) = target {
            let mask = mask as usize;
            if thread_affinity(thread) != Some(mask) {
                if set_affinity(thread, mask) == 0 {
                    failed += 1;
                } else {
                    rebound += 1;
                }
            }
        }
        if idle && prio_fn(thread) != THREAD_PRIORITY_IDLE && set_priority(thread, THREAD_PRIORITY_IDLE) == 0 {
            failed += 1;
        }
    }
    if failed > 0 && !watch.failed_once {
        watch.failed_once = true;
        tracing::warn!(
            failed,
            error = %std::io::Error::last_os_error(),
            "thread placement: the host refused to place a D3D background thread (XIAOHU_DRIVER_BG)"
        );
    }
    watch.rebound += rebound;
    let now = (watch.matched.len(), target);
    if now.0 > 0 && (target.is_some() || idle) && watch.said != Some(now) {
        tracing::info!(
            mode = ?driver_bg(),
            threads = now.0,
            mask = %target.map_or_else(|| "unchanged".to_owned(), |m| format!("{m:#x}")),
            processors = %target.map_or_else(String::new, listed),
            idle_priority = idle,
            rebound = watch.rebound,
            "thread placement: D3D background threads placed (XIAOHU_DRIVER_BG)"
        );
        watch.said = Some(now);
        watch.rebound = 0;
    }
}

/// Starts the `xiaohu-driver-bg` thread when `XIAOHU_DRIVER_BG` asks for a
/// placement: every 3 s (the runtime makes these threads lazily, and a
/// process-affinity change resets every thread's mask) it finds the D3D
/// runtime's background threads and places them. No per-frame work.
fn spawn_driver_bg_watcher(wanted: DriverBg) {
    if wanted == DriverBg::Off {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("xiaohu-driver-bg".to_owned())
        .spawn(move || {
            let cpus = query_system_cpu_sets();
            let self_tid = current_thread_id();
            let mut watch = DriverBgWatch::default();
            let mut last_target: Option<Option<u64>> = None;
            loop {
                let allowed = process_affinity_mask().unwrap_or(0) as u64;
                let target = driver_bg_mask(wanted, allowed, &cpus);
                if last_target != Some(target) {
                    last_target = Some(target);
                    if target.is_none() && wanted != DriverBg::Idle {
                        tracing::info!(
                            mode = ?wanted,
                            processors = listed(allowed),
                            "thread placement: XIAOHU_DRIVER_BG has nothing narrower than the process's processors; \
                             D3D background threads left as they are"
                        );
                    }
                }
                driver_bg_pass(&mut watch, self_tid, target, wanted == DriverBg::Idle);
                std::thread::sleep(std::time::Duration::from_secs(3));
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "thread placement: failed to spawn xiaohu-driver-bg watcher");
    }
}

/// Pure Xbox title `SetThreadGroupAffinity` mask remapper for hybrid CPUs.
///
/// The Xbox Series X title pins threads to console processors `0..13` (`0x3FFF`):
/// - Single-core pins (`mask.count_ones() == 1`): the title is seen to ask one
///   alone, `1<<13` for time-critical audio. Its main and render threads are
///   not pinned: they may be in a pool or have no mask ([`say_frame_role`]
///   says it). Mapped 1-to-1 through
///   `[p_core_primary_lps, p_core_smt_lps, e_core_lps, lpe_core_lps]` so
///   single-core pins stay dedicated to one core and low indices land on
///   distinct physical P-cores.
/// - Multi-core worker pools (`mask.count_ones() >= 2`, e.g. `0x00FF`, `0x1F00`,
///   `0x3F00`):
///   - Bits `< p_core_physical_count` map to primary physical P-core LPs.
///   - Bits `>= p_core_physical_count` spread across ALL compute-tile E-cores
///     (`e_core_lps`, strictly excluding LP-E cores!).
/// - Non-hybrid CPUs (`!topo.is_hybrid`): returns `mask` unchanged.
pub fn remap_title_affinity_mask_for(topo: &CpuTopology, mask: usize) -> usize {
    if !topo.is_hybrid || mask == 0 {
        return mask;
    }
    let mut single_order = Vec::with_capacity(
        topo.p_core_lps.len() + topo.e_core_lps.len() + topo.lpe_core_lps.len(),
    );
    single_order.extend_from_slice(&topo.p_core_primary_lps);
    for &lp in &topo.p_core_lps {
        if !topo.p_core_primary_lps.contains(&lp) {
            single_order.push(lp);
        }
    }
    single_order.extend_from_slice(&topo.e_core_lps);
    single_order.extend_from_slice(&topo.lpe_core_lps);

    if single_order.is_empty() {
        return mask;
    }

    if mask.count_ones() == 1 {
        let i = mask.trailing_zeros() as usize;
        let to = single_order.get(i).copied().map_or(i, usize::from);
        return if to < usize::BITS as usize {
            1usize << to
        } else {
            mask
        };
    }

    let all_e_mask = topo
        .e_core_lps
        .iter()
        .filter(|&&lp| u32::from(lp) < usize::BITS)
        .fold(0usize, |m, &lp| m | (1usize << lp));
    let p_slots = topo.p_core_primary_lps.len();

    let mut out = 0usize;
    for i in 0..usize::BITS as usize {
        if mask & (1usize << i) == 0 {
            continue;
        }
        if i < p_slots {
            let lp = topo.p_core_primary_lps[i] as usize;
            if lp < usize::BITS as usize {
                out |= 1usize << lp;
            }
        } else if all_e_mask != 0 && i < single_order.len() {
            out |= all_e_mask;
        } else {
            let to = single_order.get(i).copied().map_or(i, usize::from);
            if to < usize::BITS as usize {
                out |= 1usize << to;
            }
        }
    }
    if out != 0 { out } else { mask }
}

/// What `XIAOHU_HYBRID_POOL_ROOM` gives a title pool that
/// [`remap_title_affinity_mask_for`] left with fewer host processors than the
/// console gave it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PoolRoom {
    /// Default: nothing, the remap stands.
    Off,
    /// The P-cores' second halves beside the E-cores. The first halves stay
    /// free of the pool: the layer's frame threads (the frame generation pacer
    /// too) prefer them, and a thread that has to wait for a processor shows a
    /// generated picture late. (The title's main and render threads are not
    /// bound to two of them, as was thought when this was made.)
    Halves,
    /// Every P-core and compute-tile E-core processor.
    All,
}

/// The host mask of a console pool that [`remap_title_affinity_mask_for`]
/// left with fewer host processors than the console gave the pool, by `room`;
/// never LP-E. A pool that has its console width keeps `mapped`, as do
/// single-core pins, masks naming processors past the console's, and uniform
/// processors. [`PoolRoom::Halves`] also leaves alone a pool that has P-cores
/// already, P-cores without halves, and a mask that names no processor of the
/// host (it is refused, and the thread keeps every P- and E-core).
///
/// Four E-cores beside six or eight P-cores (6P+4E, 8P+4E) are the common
/// case: the recording threads' five console processors (`0x1F00`) become
/// those four E-cores, a hard mask Windows cannot leave, shared with the
/// background work steered there.
fn widen_short_pool(topo: &CpuTopology, asked: usize, mapped: usize, room: PoolRoom) -> usize {
    let width = asked.count_ones();
    if !topo.is_hybrid || width < 2 || (asked as u64) >> CONSOLE_PROCESSORS != 0 {
        return mapped;
    }
    let fast = lp_mask(&topo.p_core_lps);
    let first_halves = lp_mask(&topo.p_core_primary_lps);
    let slow = lp_mask(&topo.e_core_lps);
    let held = mapped & (fast | slow);
    if held.count_ones() >= width {
        return mapped;
    }
    match room {
        PoolRoom::All if fast | slow != 0 => fast | slow,
        PoolRoom::Halves if held != 0 && held & fast == 0 && fast != first_halves => {
            (fast & !first_halves) | slow
        }
        _ => mapped,
    }
}

/// Parses `XIAOHU_HYBRID_POOL_ROOM`: off unless `halves` (or `1`) or `all`.
fn parse_pool_room(value: Option<&std::ffi::OsStr>) -> PoolRoom {
    let words = ["0", "off", "false", "no", "halves", "1", "on", "true", "yes", "all"];
    match xiaohu_core::switch::word_in("XIAOHU_HYBRID_POOL_ROOM", value, &words) {
        Some("halves" | "1" | "on" | "true" | "yes") => PoolRoom::Halves,
        Some("all") => PoolRoom::All,
        _ => PoolRoom::Off,
    }
}

fn pool_room() -> PoolRoom {
    static ROOM: OnceLock<PoolRoom> = OnceLock::new();
    *ROOM.get_or_init(|| parse_pool_room(std::env::var_os("XIAOHU_HYBRID_POOL_ROOM").as_deref()))
}

/// What the title asks for a thread it wants on no processor in particular:
/// `!(-1 << n)` on 32 bits, `n` the processors Windows counts. The shift
/// takes `n` modulo 32, so a host with 32 or 64 gives 0 (Windows 11 takes it
/// and gives the thread every processor back, which is what the title means;
/// it asks 0 itself for one thread, whatever the count) and one with 36
/// gives `0xF` ([`wrapped_any_mask`]).
fn title_mask_of_all(processors: usize) -> usize {
    !(u32::MAX << (processors as u32 & 31)) as usize
}

/// Every one of the host's `processors`, if `mask` is what the title's mask of
/// "any processor" ([`title_mask_of_all`]) wrapped to: from 32 processors on.
/// A wrapped mask that reads like one the title also asks for by itself (the
/// job pool's `0x00FF` where the host has 40, the movie threads' `0x3FFF`, a
/// single processor) stays what it says. `None` past 64: Windows counts one
/// group to the title there, and which one is not known here.
fn wrapped_any_mask(processors: usize, mask: usize) -> Option<usize> {
    if !(32..=64).contains(&processors) || mask != title_mask_of_all(processors) {
        return None;
    }
    if mask.count_ones() == 1 || mask == CONSOLE_MASK_JOB_WORKERS || mask == CONSOLE_MASK_ALL {
        return None;
    }
    Some((u64::MAX >> (64 - processors)) as usize)
}

/// [`wrapped_any_mask`] on this host, by `XIAOHU_ANY_PROCESSOR_WRAP` (default
/// on; `0`: the title's mask is taken as it comes).
fn mended_any_mask(mask: usize) -> Option<usize> {
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| {
        let name = "XIAOHU_ANY_PROCESSOR_WRAP";
        xiaohu_core::switch::default_on_value(name, std::env::var_os(name).as_deref())
    });
    // (The first group's processors: a mask names no others.)
    if on { wrapped_any_mask(ccd_topology().logical_count, mask) } else { None }
}

/// Every P-core and compute-tile E-core processor, if `mask` is the title's
/// mask of "any processor" ([`title_mask_of_all`]) and no mask of console
/// processors: a run from the first one on that names more than the console
/// has, or exactly as many as this host has. The console's job pool
/// (`0x00FF`) reads the same as "any" where the host has eight; there it
/// stays the pool. Never LP-E.
fn any_processor_mask(topo: &CpuTopology, mask: usize) -> Option<usize> {
    let run = mask.count_ones() >= 2 && mask & mask.wrapping_add(1) == 0;
    if !topo.is_hybrid || !run || mask == CONSOLE_MASK_JOB_WORKERS {
        return None;
    }
    let past_the_console = (mask as u64) >> CONSOLE_PROCESSORS != 0;
    if !past_the_console && mask != title_mask_of_all(topo.logical_count) {
        return None;
    }
    let all = lp_mask(&topo.p_core_lps) | lp_mask(&topo.e_core_lps);
    (all != 0).then_some(all)
}

/// `XIAOHU_HYBRID_ANY_PROCESSOR` (default off until a player with such a
/// processor has tried it: the console remap once cured late generated
/// pictures): the title's mask of "any processor" gets every P- and E-core.
/// Off, it goes through the console remap.
fn any_processor_heard() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::on("XIAOHU_HYBRID_ANY_PROCESSOR"))
}

/// The host mask of a thread the title pins to one console processor, where
/// [`remap_title_affinity_mask_for`] put that processor (`mapped`) on an E-core
/// or an LP-E core: every compute-tile E-core. The one such pin the logs show
/// is 13, a sound thread: time critical, 35 to 42 % of a fast core's time
/// (measured), and on the console on a core like all others. Bound to one slow
/// core it goes before whichever recording thread is there, and has nowhere to
/// go when that core is not enough. On a P-core, on uniform processors, and
/// where the host has no such processor (Windows refuses the mask and the
/// thread keeps all) `mapped` stays.
fn widen_slow_pin(topo: &CpuTopology, asked: usize, mapped: usize) -> usize {
    let slow = lp_mask(&topo.e_core_lps);
    let on_a_slow_one = mapped & (slow | lp_mask(&topo.lpe_core_lps)) != 0;
    if topo.is_hybrid && asked.count_ones() == 1 && on_a_slow_one && slow != 0 { slow } else { mapped }
}

/// `XIAOHU_HYBRID_PIN_ROOM` (alias `VICTORY_HYBRID_PIN_ROOM`, default off):
/// [`widen_slow_pin`].
fn pin_room() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::on_either("XIAOHU_HYBRID_PIN_ROOM", "VICTORY_HYBRID_PIN_ROOM"))
}

/// The mask of [`HybridPoolsPolicy::Legacy`] for a title thread.
fn legacy_title_mask(topo: &CpuTopology, mask: usize) -> usize {
    if let Some(all) = any_processor_mask(topo, mask)
        && any_processor_heard()
    {
        return all;
    }
    let mapped = remap_title_affinity_mask_for(topo, mask);
    if mask.count_ones() == 1 {
        return if pin_room() { widen_slow_pin(topo, mask, mapped) } else { mapped };
    }
    widen_short_pool(topo, mask, mapped, pool_room())
}

/// Runtime Xbox title affinity mask remapper.
pub fn remap_title_affinity_mask(mask: usize) -> usize {
    if mode() != Mode::Hybrid {
        return mask;
    }
    legacy_title_mask(topology(), mask)
}

fn lp_mask(lps: &[u8]) -> usize {
    lps.iter()
        .filter(|&&lp| u32::from(lp) < usize::BITS)
        .fold(0usize, |m, &lp| m | (1usize << lp))
}

/// Known Xbox console mask of the title's 5 command-list recording threads
/// (`Subrender:00`..`Subrender:04`, console processors 8..12).
const CONSOLE_MASK_RECORDING_WORKERS: usize = 0x1F00;
/// Known Xbox console mask of the title's high-priority job/worker pool
/// (console processors 0..7).
const CONSOLE_MASK_JOB_WORKERS: usize = 0x00FF;
/// Every processor the console gives a title: what it asks for its movie
/// decoding threads.
const CONSOLE_MASK_ALL: usize = (1 << CONSOLE_PROCESSORS) - 1;

fn is_frame_critical_pool_name(lower: &str) -> bool {
    lower.contains("subrender")
        || lower.contains("render")
        || lower.contains("submit")
        || lower.contains("present")
        || lower.contains("flip")
        || lower.contains("job")
        || lower.contains("physics")
        || lower.contains("main")
        || lower.contains("update")
        || lower.contains("command")
}

fn is_background_pool_name(lower: &str) -> bool {
    lower.contains("stream")
        || lower.contains("decompress")
        || lower.contains("inflate")
        || lower.contains("bink")
        || lower.contains("movie")
        || lower.contains("video")
        || lower.contains("preload")
        || lower.contains("compile")
        || lower.contains("background")
        || lower.contains("telemetry")
        || lower.contains("save")
        || lower.contains("http")
        || lower.contains("packfile")
        || lower.contains("loader")
        || lower.contains("fileio")
        || lower.contains("file_io")
}

/// Classifies a title thread's pool role from its requested console affinity
/// mask, Win32 thread priority, and optional thread description:
/// - Single-core pins (`mask.count_ones() <= 1`) -> [`TitlePoolRole::SingleCorePin`].
/// - Known frame-critical pools (`0x1F00` recording workers, `0x00FF` job
///   workers) always stay [`TitlePoolRole::FrameCritical`].
/// - Named frame-critical pools stay [`TitlePoolRole::FrameCritical`]; named
///   streaming/decompression/movie/background pools become
///   [`TitlePoolRole::Background`].
/// - Low-priority multi-core pools (`priority < 0`, e.g. `BELOW_NORMAL = -1`
///   streaming/async or `LOWEST = -2` movie decode) become
///   [`TitlePoolRole::Background`]; normal and elevated pools (including
///   `0x3F00` `TIME_CRITICAL` audio and `ABOVE_NORMAL` workers) stay
///   [`TitlePoolRole::FrameCritical`].
pub fn classify_title_pool(
    mask: usize,
    priority: Option<i32>,
    description: Option<&str>,
) -> TitlePoolRole {
    if mask.count_ones() <= 1 {
        return TitlePoolRole::SingleCorePin;
    }
    if mask == CONSOLE_MASK_RECORDING_WORKERS || mask == CONSOLE_MASK_JOB_WORKERS {
        return TitlePoolRole::FrameCritical;
    }
    if let Some(desc) = description.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = desc.to_ascii_lowercase();
        if is_frame_critical_pool_name(&lower) {
            return TitlePoolRole::FrameCritical;
        }
        if is_background_pool_name(&lower) {
            return TitlePoolRole::Background;
        }
    }
    const THREAD_PRIORITY_ERROR_RETURN: i32 = i32::MAX;
    if let Some(prio) = priority
        && prio != THREAD_PRIORITY_ERROR_RETURN
        && prio < 0
    {
        return TitlePoolRole::Background;
    }
    TitlePoolRole::FrameCritical
}

/// Pure hybrid placement planner for a title thread's `SetThreadGroupAffinity`
/// / `SetThreadAffinityMask` request under [`HybridPoolsPolicy`].
///
/// - Non-hybrid CPUs or zero mask: returns `mask` unchanged with no soft set.
/// - [`HybridPoolsPolicy::Legacy`]: the v3.1.6 remap (`remap_title_affinity_mask_for`),
///   widened where a pool would lose processors if `XIAOHU_HYBRID_POOL_ROOM`
///   asks for it ([`widen_short_pool`]), no soft CPU-set change.
/// - [`HybridPoolsPolicy::PcoreFirst`]:
///   - Single-core pins (`SingleCorePin` or `mask.count_ones() == 1`): identical
///     to legacy 1:1 pin through `[p_primary, p_smt, e, lpe]`.
///   - Frame-critical multi-core pools: all P-core logical processors (both SMT
///     siblings allowed) when `mask.count_ones() <= topo.p_core_lps.len()`,
///     spilling onto compute-tile E-cores (`all_p | all_e`, strictly excluding
///     LP-E) with soft `PCores` preference only when the pool is wider than the
///     P-core LP count.
///   - Background multi-core pools: compute-tile hard mask (`all_p | all_e`,
///     strictly excluding LP-E) with soft `ECores` preference when at least
///     [`MIN_OFFLOAD_E_CORES`] compute-tile E-cores exist (else `ComputeTile`).
/// - [`HybridPoolsPolicy::Soft`]:
///   - Drops restrictive hard masks (`hard_mask = None`) on 2-tier P+E CPUs; on
///     3-tier CPUs with SoC LP-E cores, keeps `hard_mask = Some(all_p | all_e)`
///     strictly to keep LP-E excluded while leaving P+E unrestricted.
///   - Applies soft `SetThreadSelectedCpuSets`: `PCores` for frame-critical and
///     single-core pins (P preferred over P+E), `ECores` (when `>= 4` E-cores,
///     else `ComputeTile`) for background pools.
pub fn plan_hybrid_affinity(
    topo: &CpuTopology,
    mask: usize,
    policy: HybridPoolsPolicy,
    role: TitlePoolRole,
) -> HybridAffinityPlan {
    if !topo.is_hybrid || mask == 0 {
        return HybridAffinityPlan {
            hard_mask: Some(mask),
            soft_target: SoftCpuSetTarget::None,
        };
    }
    if policy == HybridPoolsPolicy::Legacy {
        return HybridAffinityPlan {
            hard_mask: Some(legacy_title_mask(topo, mask)),
            soft_target: SoftCpuSetTarget::None,
        };
    }

    let all_p_mask = lp_mask(&topo.p_core_lps);
    let all_e_mask = lp_mask(&topo.e_core_lps);
    let compute_tile_mask = all_p_mask | all_e_mask;
    let has_offload_e = topo.e_core_sets.len() >= MIN_OFFLOAD_E_CORES;

    match policy {
        HybridPoolsPolicy::Legacy => unreachable!(),
        HybridPoolsPolicy::PcoreFirst => {
            if mask.count_ones() == 1 || role == TitlePoolRole::SingleCorePin {
                return HybridAffinityPlan {
                    hard_mask: Some(remap_title_affinity_mask_for(topo, mask)),
                    soft_target: SoftCpuSetTarget::None,
                };
            }
            match role {
                TitlePoolRole::SingleCorePin => unreachable!(),
                TitlePoolRole::FrameCritical => {
                    let needed = mask.count_ones() as usize;
                    if all_p_mask != 0 && needed <= topo.p_core_lps.len() {
                        HybridAffinityPlan {
                            hard_mask: Some(all_p_mask),
                            soft_target: SoftCpuSetTarget::PCores,
                        }
                    } else if compute_tile_mask != 0 {
                        HybridAffinityPlan {
                            hard_mask: Some(compute_tile_mask),
                            soft_target: SoftCpuSetTarget::PCores,
                        }
                    } else {
                        HybridAffinityPlan {
                            hard_mask: Some(remap_title_affinity_mask_for(topo, mask)),
                            soft_target: SoftCpuSetTarget::None,
                        }
                    }
                }
                TitlePoolRole::Background => {
                    if compute_tile_mask != 0 {
                        HybridAffinityPlan {
                            hard_mask: Some(compute_tile_mask),
                            soft_target: if has_offload_e {
                                SoftCpuSetTarget::ECores
                            } else {
                                SoftCpuSetTarget::ComputeTile
                            },
                        }
                    } else {
                        HybridAffinityPlan {
                            hard_mask: Some(remap_title_affinity_mask_for(topo, mask)),
                            soft_target: SoftCpuSetTarget::None,
                        }
                    }
                }
            }
        }
        HybridPoolsPolicy::Soft | HybridPoolsPolicy::Wide => {
            let hard_mask = if !topo.lpe_core_lps.is_empty() && compute_tile_mask != 0 {
                Some(compute_tile_mask)
            } else {
                None
            };
            let soft_target = match role {
                TitlePoolRole::FrameCritical if policy == HybridPoolsPolicy::Wide => {
                    SoftCpuSetTarget::ComputeTile
                }
                TitlePoolRole::SingleCorePin | TitlePoolRole::FrameCritical => {
                    if !topo.p_core_sets.is_empty() {
                        SoftCpuSetTarget::PCores
                    } else {
                        SoftCpuSetTarget::ComputeTile
                    }
                }
                TitlePoolRole::Background => {
                    if has_offload_e {
                        SoftCpuSetTarget::ECores
                    } else {
                        SoftCpuSetTarget::ComputeTile
                    }
                }
            };
            HybridAffinityPlan {
                hard_mask,
                soft_target,
            }
        }
    }
}

fn query_thread_priority_and_desc(thread: *mut c_void) -> (Option<i32>, Option<String>) {
    const THREAD_PRIORITY_ERROR_RETURN: i32 = i32::MAX;
    let prio = get_thread_priority_fn()
        .map(|f| f(thread))
        .filter(|&p| p != THREAD_PRIORITY_ERROR_RETURN);
    let desc = thread_description(thread);
    (prio, desc)
}

/// Logs each unique `(console_mask, role)` remapped under an opt-in
/// `XIAOHU_HYBRID_POOLS` policy once at info level so tester logs confirm
/// exact pool placement.
fn said_hybrid_pool(
    console_mask: u64,
    role: TitlePoolRole,
    policy: HybridPoolsPolicy,
    hard_mask: Option<u64>,
    soft_target: SoftCpuSetTarget,
    accepted: bool,
) {
    static SAID: Mutex<BTreeSet<(u64, TitlePoolRole)>> = Mutex::new(BTreeSet::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if !said.insert((console_mask, role)) {
        return;
    }
    let hard = hard_mask.map_or_else(|| "unrestricted".to_owned(), listed);
    tracing::info!(
        policy = ?policy,
        role = ?role,
        console = listed(console_mask),
        hard = %hard,
        soft = ?soft_target,
        accepted,
        "thread placement: hybrid pool policy placed title thread"
    );
}

/// Why the host has no core for each console processor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NoCores {
    /// The host would not describe its cores.
    NotTold,
    /// Its processors are in more than one group: a thread's mask names
    /// processors of one group only.
    Groups,
    /// It has this many cores of its fastest kind, fewer than the console
    /// has processors.
    Few(usize),
}

/// The host's cores of its fastest kind in the host's order, as the mask of
/// each core's processors: the first [`CONSOLE_PROCESSORS`] of them, one
/// for each console processor.
fn cores() -> &'static Result<[u64; CONSOLE_PROCESSORS], NoCores> {
    static CORES: OnceLock<Result<[u64; CONSOLE_PROCESSORS], NoCores>> = OnceLock::new();
    CORES.get_or_init(|| {
        let cores = host_cores();
        match &cores {
            Ok(cores) => tracing::info!(
                "thread placement: a console processor is a host core; console processors 0 to {} are the host's \
                 processors {}",
                CONSOLE_PROCESSORS - 1,
                cores.iter().map(|&core| listed(core)).collect::<Vec<_>>().join(", ")
            ),
            Err(why) => tracing::info!(
                "thread placement: the host has no core for each of the console's {CONSOLE_PROCESSORS} processors \
                 ({}); the title's placement of its threads is not passed on",
                match why {
                    NoCores::NotTold => "it would not describe its cores".to_owned(),
                    NoCores::Groups => "its processors are in more than one group".to_owned(),
                    NoCores::Few(cores) => format!("it has {cores} cores of its fastest kind"),
                }
            ),
        }
        cores
    })
}

/// `RelationProcessorCore`.
const CORE: u32 = 0;
/// `RelationCache`.
const CACHE: u32 = 2;

/// The host's description of itself by `relation`
/// (`GetLogicalProcessorInformationEx`): of each entry, its bytes.
fn described(relation: u32) -> Option<Vec<Vec<u8>>> {
    let describe = host!("kernel32.dll", "GetLogicalProcessorInformationEx": extern "system" fn(u32, *mut u8, *mut u32) -> i32);
    let mut len = 0u32;
    describe(relation, std::ptr::null_mut(), &mut len);
    // (In 8-byte words: the entries hold 8-byte masks.)
    let mut words = vec![0u64; (len as usize).div_ceil(8)];
    if len == 0 || describe(relation, words.as_mut_ptr().cast(), &mut len) == 0 {
        return None;
    }
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).take(len as usize).collect();
    let mut entries = Vec::new();
    let mut at = 0;
    while at + 8 <= bytes.len() {
        let size = word(&bytes, at + 4, 4) as usize;
        if size < 8 || at + size > bytes.len() {
            return None;
        }
        if word(&bytes, at, 4) as u32 == relation {
            entries.push(bytes[at..at + size].to_vec());
        }
        at += size;
    }
    Some(entries)
}

/// The `n` bytes of `bytes` at `at` as a number.
fn word(bytes: &[u8], at: usize, n: usize) -> u64 {
    bytes[at..at + n].iter().rev().fold(0u64, |v, &b| v << 8 | u64::from(b))
}

/// The host's cores: of each, its efficiency class and its processors.
fn classed_cores() -> Result<Vec<(u8, u64)>, NoCores> {
    /// A `SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX` of a core with one group:
    /// relationship and size, flags, efficiency class, 20 reserved bytes,
    /// the group count at 30, the group's mask at 32 and its number at 40.
    const ENTRY: usize = 48;
    if let Some(made_up) = simulated_cpu_sets() {
        return Ok(cores_of(made_up));
    }
    let mut found = Vec::new();
    for entry in described(CORE).ok_or(NoCores::NotTold)? {
        if entry.len() < ENTRY {
            return Err(NoCores::NotTold);
        }
        if word(&entry, 30, 2) != 1 || word(&entry, 40, 2) != 0 {
            return Err(NoCores::Groups);
        }
        found.push((entry[9], word(&entry, 32, 8)));
    }
    Ok(found)
}

/// Group-0 L3 caches reported by `RelationCache` as `(size_bytes, lp_mask)`.
fn l3_caches() -> Vec<(u64, u64)> {
    /// A cache's entry: its level at 8, its size at 12, its processors'
    /// mask at 40 and their group at 48.
    const ENTRY: usize = 56;
    described(CACHE)
        .unwrap_or_default()
        .iter()
        .filter(|entry| entry.len() >= ENTRY && entry[8] == 3 && word(entry, 48, 2) == 0)
        .map(|entry| (word(entry, 12, 4), word(entry, 40, 8)))
        .collect()
}

/// The processors under the largest L3 cache(s), restricted to the fastest core class.
///
/// On symmetric multi-CCD CPUs, equally sized L3 domains would otherwise be
/// unioned and disable `fast` placement. When `pin_symmetric_ccd` is true, pick
/// the lowest-numbered domain only when it can provide all console processors;
/// otherwise preserve the union.
fn largest_cache_mask_with(caches: &[(u64, u64)], fast: u64, pin_symmetric_ccd: bool) -> u64 {
    // Union mode takes all largest eligible domains; neither order nor duplicate records matter.
    if !pin_symmetric_ccd {
        let mut largest = 0;
        let mut union = 0;
        for &(size, mask) in caches {
            let eligible = mask & fast;
            if eligible == 0 || size < largest {
                continue;
            }
            if size > largest {
                largest = size;
                union = 0;
            }
            union |= eligible;
        }
        return union;
    }
    let largest = caches
        .iter()
        .filter(|(_, mask)| *mask & fast != 0)
        .map(|(size, _)| *size)
        .max();
    let Some(largest) = largest else {
        return 0;
    };
    let mut masks: Vec<u64> = caches
        .iter()
        .filter(|(size, mask)| *size == largest && *mask & fast != 0)
        .map(|(_, mask)| *mask & fast)
        .collect();
    masks.sort_unstable();
    masks.dedup();
    masks.sort_unstable_by_key(|mask| mask.trailing_zeros());
    if masks.len() > 1
        && let Some(mask) = masks
            .iter()
            .copied()
            .find(|mask| mask.count_ones() >= CONSOLE_PROCESSORS as u32)
    {
        return mask;
    }
    masks.into_iter().fold(0, |all, mask| all | mask)
}

#[cfg(test)]
fn largest_cache_mask(caches: &[(u64, u64)], fast: u64) -> u64 {
    largest_cache_mask_with(caches, fast, true)
}

fn fast_mask(cores: &[(u8, u64)]) -> Option<u64> {
    let fastest = cores.iter().map(|core| core.0).max()?;
    Some(cores.iter().filter(|core| core.0 == fastest).fold(0u64, |all, core| all | core.1))
}

/// Pure selector for [`better`] given `(efficiency_class, lp_mask)` cores and
/// L3 `(size_bytes, lp_mask)` caches.
fn select_better_mask_with(
    cores: &[(u8, u64)],
    caches: &[(u64, u64)],
    pin_symmetric_ccd: bool,
) -> Option<u64> {
    let fast = fast_mask(cores)?;
    let under = largest_cache_mask_with(caches, fast, pin_symmetric_ccd);
    Some(if under & fast != 0 { under & fast } else { fast })
}

#[cfg(test)]
fn select_better_mask(cores: &[(u8, u64)], caches: &[(u64, u64)]) -> Option<u64> {
    select_better_mask_with(cores, caches, true)
}

struct Placement {
    title: u64,
    // One sibling per physical core on the larger-L3 X3D domain, then the smaller-L3 domain.
    preload_large: u64,
    preload_small: u64,
}

/// Only asymmetric two-domain L3 layouts (dual-CCD X3D). During startup warmup
/// the title is waiting on pipeline compilation, so NVIDIA compiler workers
/// can target the larger L3 (3D V-Cache) physical cores first and restore
/// their affinity mask immediately after each compile (when `XIAOHU_PRELOAD_CORES=1`).
fn preload_cores(cores: &[(u8, u64)], caches: &[(u64, u64)]) -> Option<(u64, u64)> {
    let &[(a, first), (b, second)] = caches else { return None };
    if a == b || a == 0 || b == 0 || first & second != 0 || first == 0 || second == 0 {
        return None;
    }
    let (large, small) = if a > b { (first, second) } else { (second, first) };
    let mut seen = 0;
    let mut large_cpus = 0;
    let mut small_cpus = 0;
    for &(_, core) in cores {
        let in_large = core & large != 0;
        let in_small = core & small != 0;
        if core == 0
            || core & seen != 0
            || (in_large && core & large != core)
            || (in_small && core & small != core)
            || (in_large && in_small)
        {
            return None;
        }
        seen |= core;
        let first_sibling = core & core.wrapping_neg();
        if in_large {
            large_cpus |= first_sibling;
        } else if in_small {
            small_cpus |= first_sibling;
        }
    }
    (seen == (first | second) && large_cpus != 0).then_some((large_cpus, small_cpus))
}

// GroupCount occupies two formerly reserved bytes. The older layout
// has one GroupMask at the same offset and reports zero in those bytes.
fn single_group_cache(entry: &[u8]) -> bool {
    word(entry, 16, 4) == 0 && word(entry, 38, 2) <= 1
}

fn select_placement(
    cores: &[(u8, u64)],
    caches: &[(u64, u64)],
    mode: Mode,
    pin_symmetric_ccd: bool,
) -> Option<Placement> {
    if mode != Mode::Fast {
        return None;
    }
    let title = select_better_mask_with(cores, caches, pin_symmetric_ccd)?;
    let (preload_large, preload_small) = preload_cores(cores, caches).unwrap_or_default();
    Some(Placement { title, preload_large, preload_small })
}

/// The host's better cores, as a mask of their processors: of its cores of
/// the fastest class, those under the largest third-level cache where cache
/// sizes differ, or one sufficiently large domain when equal-sized L3 caches
/// span multiple CCDs (unless `XIAOHU_SYMMETRIC_CCD_PIN=0`); otherwise all of
/// that class. Also collects physical-core masks per L3 domain for opt-in
/// NVIDIA warmup preload (`XIAOHU_PRELOAD_CORES=1`) when the cache topology is
/// complete and covers `system`. `None` where the host does not describe its
/// cores or has several processor groups.
fn better(system: u64) -> Option<Placement> {
    let cores = classed_cores().ok()?;
    let entries = described(CACHE).unwrap_or_default();
    let mut complete = true;
    let mut caches = Vec::new();
    for entry in entries {
        // Level, size, type and group count precede the first GROUP_AFFINITY.
        if entry.len() < 56 || entry[8] > 3 {
            complete = false;
            continue;
        }
        if entry[8] == 3 {
            if word(&entry, 48, 2) != 0 {
                complete = false;
                continue;
            }
            complete &= single_group_cache(&entry);
            caches.push((word(&entry, 12, 4), word(&entry, 40, 8)));
        }
    }
    let mut placement = select_placement(&cores, &caches, mode(), symmetric_ccd_pin_enabled())?;
    if !complete || cores.iter().fold(0, |all, core| all | core.1) != system {
        placement.preload_large = 0;
        placement.preload_small = 0;
    }
    Some(placement)
}

// Count each SMT pair once, even when only its second sibling is allowed.
// Incomplete topology keeps the build's previous default.
fn physical_count(cores: &[(u8, u64)], wanted: u64, system: u64) -> Option<usize> {
    let mut seen = 0;
    let mut count = 0;
    for &(_, mask) in cores {
        if mask == 0 || seen & mask != 0 {
            return None;
        }
        seen |= mask;
        count += usize::from(mask & wanted != 0);
    }
    (seen == system && system != 0).then_some(count)
}

fn fast_cores_from_description(
    cores: &[(u8, u64)],
    entries: Option<Vec<Vec<u8>>>,
    system: u64,
    allowed: u64,
    pin_symmetric_ccd: bool,
) -> Option<usize> {
    let mut complete = entries.is_some();
    let mut caches = Vec::new();
    for entry in entries.unwrap_or_default() {
        // Level, size, type and group count precede the first GROUP_AFFINITY.
        if entry.len() < 56 || entry[8] > 3 {
            complete = false;
            continue;
        }
        if entry[8] == 3 {
            if word(&entry, 48, 2) != 0 {
                complete = false;
                continue;
            }
            complete &= single_group_cache(&entry);
            caches.push((word(&entry, 12, 4), word(&entry, 40, 8)));
        }
    }
    let fast = fast_mask(cores)?;
    // Low-power cores may sit outside L3. Without L3, use one domain.
    let l3_union = caches.iter().fold(0, |all, cache| all | cache.1);
    complete &= caches.is_empty() || fast & !l3_union == 0;
    if !complete {
        return None;
    }
    let title = select_better_mask_with(cores, &caches, pin_symmetric_ccd)?;
    // With the first CCD excluded, chosen() leaves the process unbound.
    // Include equal L3 domains, still excluding slower core classes.
    let wanted = if pin_symmetric_ccd && title & allowed == 0 {
        select_better_mask_with(cores, &caches, false)?
    } else {
        title
    };
    physical_count(cores, wanted & allowed, system)
}

/// Physical cores in the preferred domain available to this process at startup.
/// Returns `None` for incomplete processor-group or cache data, including
/// reported L3 domains that leave any fastest-class processor uncovered.
pub fn fast_core_count() -> Option<usize> {
    static FAST: OnceLock<Option<usize>> = OnceLock::new();
    *FAST.get_or_init(|| {
        let (allowed, system) = process_affinity_masks()?;
        let cores = classed_cores().ok()?;
        fast_cores_from_description(
            &cores,
            described(CACHE),
            system as u64,
            allowed as u64,
            symmetric_ccd_pin_enabled(),
        )
    })
}

/// Fast physical cores and hardware threads usable by this process within one
/// shared last-level (L3) cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FastL3Domain {
    /// Physical cores of the fastest efficiency class inside one shared L3 cache
    /// that have at least one logical processor allowed to this process.
    pub cores: usize,
    /// Hardware threads on those fast cores inside that same shared L3 cache
    /// that are allowed to this process.
    pub threads: usize,
}

/// Pure calculation of fast physical cores and hardware threads available to
/// this process within one shared last-level (L3) cache.
///
/// Returns `None` whenever the topology is incomplete, inconsistent, or lacks
/// L3 cache data covering all fast cores, so callers stay OFF when unsure.
pub fn fast_l3_domain(
    cores: &[(u8, u64)],
    caches: &[(u64, u64)],
    system: u64,
    allowed: u64,
    bound: Option<u64>,
) -> Option<FastL3Domain> {
    if system == 0 || cores.is_empty() || caches.is_empty() {
        return None;
    }
    if allowed == 0 || allowed & !system != 0 {
        return None;
    }
    let mut seen = 0u64;
    let mut fastest = 0u8;
    for &(class, mask) in cores {
        if mask == 0 || seen & mask != 0 {
            return None;
        }
        seen |= mask;
        fastest = fastest.max(class);
    }
    if seen != system {
        return None;
    }
    let fast = cores
        .iter()
        .filter(|&&(class, _)| class == fastest)
        .fold(0u64, |all, &(_, mask)| all | mask);
    if fast == 0 {
        return None;
    }

    let mut domains: Vec<(u64, u64)> = Vec::with_capacity(caches.len());
    for &(size, mask) in caches {
        if size == 0 || mask == 0 || mask & !system != 0 {
            return None;
        }
        domains.push((size, mask));
    }
    domains.sort_unstable();
    domains.dedup();
    let mut l3_union = 0u64;
    for &(_, mask) in &domains {
        if mask & l3_union != 0 {
            return None;
        }
        l3_union |= mask;
    }
    if fast & !l3_union != 0 {
        return None;
    }
    for &(class, core_mask) in cores {
        if class == fastest && !domains.iter().any(|&(_, l3_mask)| core_mask & l3_mask == core_mask)
        {
            return None;
        }
    }

    let effective = bound.map_or(allowed, |b| allowed & b);
    let usable = fast & effective;
    let mut best = FastL3Domain { cores: 0, threads: 0 };
    let mut best_key = (0usize, 0usize, 0u64);
    for &(size, l3_mask) in &domains {
        let in_l3 = usable & l3_mask;
        if in_l3 == 0 {
            continue;
        }
        let phys = cores
            .iter()
            .filter(|&&(class, cm)| class == fastest && cm & in_l3 != 0)
            .count();
        let threads = in_l3.count_ones() as usize;
        let key = (threads, phys, size);
        if key > best_key {
            best_key = key;
            best = FastL3Domain { cores: phys, threads };
        }
    }
    Some(best)
}

fn fast_l3_domain_from_raw_cache(
    cores: &[(u8, u64)],
    entries: Option<Vec<Vec<u8>>>,
    system: u64,
    allowed: u64,
    bound: Option<u64>,
) -> Option<FastL3Domain> {
    let entries = entries?;
    let mut caches = Vec::new();
    for entry in entries {
        // Level, size, type and group count precede the first GROUP_AFFINITY.
        if entry.len() < 56 || entry[8] > 3 {
            return None;
        }
        if entry[8] == 3 {
            if word(&entry, 48, 2) != 0 || !single_group_cache(&entry) {
                return None;
            }
            caches.push((word(&entry, 12, 4), word(&entry, 40, 8)));
        }
    }
    fast_l3_domain(cores, &caches, system, allowed, bound)
}

/// Whether hybrid placement may put the title's recording-worker pool on efficiency cores.
pub fn recording_workers_on_slow_cores() -> bool {
    mode() == Mode::Hybrid
        && topology().is_hybrid
        && title_affinity_mode() == TitleAffinityMode::Remap
        && recorders_may_use_e_cores(hybrid_pools_policy())
}

/// [`HybridPoolsPolicy::Legacy`] puts the pool there, [`HybridPoolsPolicy::Wide`] lets
/// Windows do so. The other two keep it on the fast cores while it fits.
fn recorders_may_use_e_cores(policy: HybridPoolsPolicy) -> bool {
    matches!(policy, HybridPoolsPolicy::Legacy | HybridPoolsPolicy::Wide)
}

/// Fast physical cores and hardware threads available to this process within
/// one shared last-level (L3) cache. Returns `None` when topology, affinity,
/// or cache data is incomplete, multi-group, or inconsistent.
pub fn fast_shared_l3_domain() -> Option<FastL3Domain> {
    static DOMAIN: OnceLock<Option<FastL3Domain>> = OnceLock::new();
    *DOMAIN.get_or_init(|| {
        let (allowed, system) = process_affinity_masks()?;
        let cores = classed_cores().ok()?;
        let bound = bound_to().map(|m| m as u64);
        fast_l3_domain_from_raw_cache(
            &cores,
            described(CACHE),
            system as u64,
            allowed as u64,
            bound,
        )
    })
}

/// What `XIAOHU_CORES` / `VICTORY_CORES` / `VICTORY_HYBRID_PCORE` /
/// `VICTORY_TITLE_UNPACK_AFFINITY` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Fast,
    Hybrid,
    Title,
    Free,
}

/// Parses `XIAOHU_CORES` (`fast`, `hybrid`, `title` or `free`), as
/// [`xiaohu_core::switch::word`] reads it: anything else is [`Mode::Fast`].
fn parse_mode_with_hybrid(value: Option<&std::ffi::OsStr>, cpu_is_hybrid: bool) -> Mode {
    match xiaohu_core::switch::word_in("XIAOHU_CORES", value, &["fast", "hybrid", "title", "free"]) {
        Some("title") => Mode::Title,
        Some("free") => Mode::Free,
        Some("hybrid") => if cpu_is_hybrid { Mode::Hybrid } else { Mode::Fast },
        _ => Mode::Fast,
    }
}

/// Pure mode resolution across `XIAOHU_CORES` / `VICTORY_CORES`,
/// `VICTORY_HYBRID_PCORE`, and `VICTORY_TITLE_UNPACK_AFFINITY`.
fn resolve_mode(
    cores_env: Option<&str>,
    unpack_env: Option<&str>,
    hybrid_pcore: bool,
    cpu_is_hybrid: bool,
) -> Mode {
    if let Some(raw) = cores_env.map(str::trim).filter(|s| !s.is_empty()) {
        return parse_mode_with_hybrid(Some(std::ffi::OsStr::new(raw)), cpu_is_hybrid);
    }

    if hybrid_pcore && cpu_is_hybrid {
        return Mode::Hybrid;
    }

    if let Some(raw) = unpack_env.map(str::trim).filter(|s| !s.is_empty()) {
        if raw.eq_ignore_ascii_case("title") {
            return Mode::Title;
        }
        if raw.eq_ignore_ascii_case("free")
            || raw == "0"
            || raw.eq_ignore_ascii_case("off")
            || raw.eq_ignore_ascii_case("false")
        {
            return Mode::Free;
        }
        if raw == "1"
            || raw.eq_ignore_ascii_case("on")
            || raw.eq_ignore_ascii_case("true")
            || raw.eq_ignore_ascii_case("fast")
        {
            return Mode::Fast;
        }
        tracing::warn!(
            value = raw,
            "thread placement: VICTORY_TITLE_UNPACK_AFFINITY unrecognized; fast is used"
        );
    }

    Mode::Fast
}

/// The mode, read when first asked ([`start`]).
fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let cores_env = std::env::var("XIAOHU_CORES")
            .or_else(|_| std::env::var("VICTORY_CORES"))
            .ok();
        let unpack_env = std::env::var("VICTORY_TITLE_UNPACK_AFFINITY").ok();
        let cpu_is_hybrid = topology().is_hybrid;
        let hybrid_asked =
            hybrid_pcore_enabled() || hybrid_pools_policy() != HybridPoolsPolicy::Legacy;
        let m = resolve_mode(
            cores_env.as_deref(),
            unpack_env.as_deref(),
            hybrid_asked,
            cpu_is_hybrid,
        );
        if m == Mode::Free {
            tracing::info!("thread placement: free mode; nothing is bound");
        }
        m
    })
}

/// Prefer the domain with the most eligible physical cores, then the larger
/// L3, then the lowest logical processor. Preserve SMT within that domain.
fn shared_l3_mask(cores: &[(u8, u64)], caches: &[(u64, u64)], allowed: u64) -> Option<u64> {
    let fastest = cores.iter().filter(|c| c.1 & allowed != 0).map(|c| c.0).max()?;
    let fast = cores.iter().filter(|c| c.0 == fastest).fold(0, |m, c| m | c.1) & allowed;
    let (_, _, _, mask) = caches.iter().filter_map(|&(bytes, domain)| {
        let mask = domain & fast;
        let count = cores.iter().filter(|c| c.1 & mask != 0).count();
        (count >= 2 && bytes > 0).then_some((
            count, bytes, std::cmp::Reverse(mask.trailing_zeros()), mask,
        ))
    }).max()?;
    (mask != allowed).then_some(mask)
}

fn frame_cache_mask() -> Option<usize> {
    static MASK: OnceLock<Option<usize>> = OnceLock::new();
    *MASK.get_or_init(|| {
        if !xiaohu_core::switch::on("XIAOHU_FRAME_CACHE") {
            return None;
        }
        match mode() {
            Mode::Fast => (),
            Mode::Hybrid if title_affinity_mode() == TitleAffinityMode::Remap
                && hybrid_pools_policy() == HybridPoolsPolicy::Legacy => (),
            _ => return None,
        }
        let allowed = process_affinity_mask()?;
        let mask = shared_l3_mask(&classed_cores().ok()?, &l3_caches(), allowed as u64)? as usize;
        if bound_to().is_some_and(|bound| mask & bound != mask) {
            return None;
        }
        Some(mask)
    })
}

/// Stable roles identified by the title's per-frame hooks.
#[derive(Clone, Copy)]
pub enum CriticalFrameRole {
    Render,
    Simulation,
}

static CRITICAL_IDEALS: OnceLock<[u8; 2]> = OnceLock::new();

/// Identify six complete SMT pairs in the process mask. Core indices identify
/// siblings even when Windows numbers their LPs nonconsecutively.
fn critical_ideals(entries: &[CpuSetEntry], allowed: usize) -> Option<[u8; 2]> {
    if allowed.count_ones() != 12 {
        return None;
    }
    let mut domain = None;
    let mut pairs = BTreeMap::<u8, usize>::new();
    for e in entries.iter().filter(|e| e.group == 0) {
        let bit = 1usize.checked_shl(u32::from(e.logical_processor))?;
        if allowed & bit == 0 {
            continue;
        }
        let class = (e.efficiency_class, e.last_level_cache);
        if *domain.get_or_insert(class) != class {
            return None;
        }
        *pairs.entry(e.core_index).or_default() |= bit;
    }
    if pairs.len() != 6 || pairs.values().any(|pair| pair.count_ones() != 2) {
        return None;
    }
    let mut primaries = pairs.values().map(|pair| pair.trailing_zeros() as u8);
    Some([primaries.next()?, primaries.next()?])
}

#[derive(Clone, Copy)]
enum HintState {
    First,
    Retry(u8),
    Done,
}

impl HintState {
    fn enter(self, retry: bool, apply: impl FnOnce() -> bool) -> Self {
        match self {
            Self::Done => Self::Done,
            Self::Retry(n) if n > 0 => Self::Retry(n - 1),
            _ if apply() || !retry => Self::Done,
            // Retry the first miss immediately on the next entry, then limit
            // OS queries to once per 64 entries while the mask is restricted.
            Self::First => Self::Retry(0),
            Self::Retry(_) => Self::Retry(63),
        }
    }
}

/// The group-0 processors of the CPU sets `ids`.
fn processors_of_sets(entries: &[CpuSetEntry], ids: &[u32]) -> u64 {
    entries
        .iter()
        .filter(|e| e.group == 0 && e.logical_processor < 64 && ids.contains(&e.id))
        .fold(0, |mask, e| mask | (1u64 << e.logical_processor))
}

/// The processors the calling thread was wished onto (its selected CPU sets);
/// 0: no wish.
fn wished_processors() -> u64 {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadSelectedCpuSets};
    let mut ids = [0u32; 256];
    let mut count = 0u32;
    // SAFETY: the calling thread's pseudo-handle, and a buffer of that size.
    let ok = unsafe {
        GetThreadSelectedCpuSets(
            GetCurrentThread(),
            ids.as_mut_ptr(),
            ids.len() as u32,
            &mut count,
        )
    };
    if ok == 0 || count == 0 {
        return 0;
    }
    processors_of_sets(&query_system_cpu_sets(), &ids[..(count as usize).min(ids.len())])
}

/// Says once for each role on which processors the title's thread may run, as
/// it does its first frame.
fn say_frame_role(role: CriticalFrameRole) {
    static SAID: [std::sync::atomic::AtomicBool; 2] =
        [const { std::sync::atomic::AtomicBool::new(false) }; 2];
    let said = &SAID[role as usize];
    if said.load(Relaxed) || said.swap(true, Relaxed) {
        return;
    }
    // SAFETY: the calling thread's pseudo-handle.
    let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThread() };
    let bound = thread_affinity(thread).unwrap_or(0) as u64;
    let topo = topology();
    let slow = topo
        .e_core_lps
        .iter()
        .chain(&topo.lpe_core_lps)
        .filter(|lp| **lp < 64)
        .fold(0u64, |mask, lp| mask | (1u64 << *lp));
    tracing::info!(
        thread = match role {
            CriticalFrameRole::Render => "render",
            CriticalFrameRole::Simulation => "update",
        },
        bound = listed(bound),
        wished = listed(wished_processors()),
        slow = listed(bound & slow),
        "thread placement: the processors one of the title's two frame threads may run on (bound), the ones Windows was asked to prefer (wished; empty: none), and which of the bound ones are slow cores"
    );
}

/// Hint once successfully on each participating OS thread. A thread serving both roles
/// keeps its first hint. Windows retains the final dispatch decision.
pub fn hint_critical_frame_role(role: CriticalFrameRole) {
    say_frame_role(role);
    let Some(ideals) = CRITICAL_IDEALS.get() else { return };
    thread_local! {
        static HINT: std::cell::Cell<HintState> = const { std::cell::Cell::new(HintState::First) };
    }
    HINT.with(|hint| {
        let state = hint.get();
        if !matches!(state, HintState::Done) {
            hint.set(state.enter(xiaohu_gpu::critical_ideal_retry(), || {
                apply_critical_ideal(ideals[role as usize])
            }));
        }
    });
}

fn apply_critical_ideal(lp: u8) -> bool {
    use windows_sys::Win32::System::SystemInformation::GROUP_AFFINITY;
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, GetThreadGroupAffinity, SetThreadIdealProcessor,
    };

    let mut affinity = GROUP_AFFINITY::default();
    // SAFETY: current-thread pseudo-handle and a writable GROUP_AFFINITY.
    unsafe {
        let thread = GetCurrentThread();
        GetThreadGroupAffinity(thread, &mut affinity) != 0
            && affinity.Group == 0
            && affinity.Mask & (1usize << lp) != 0
            && SetThreadIdealProcessor(thread, u32::from(lp)) != u32::MAX
    }
}

/// One startup event. CPU set IDs and group-local LP numbers are different
/// namespaces; the per-core map connects them and exposes SMT siblings.
fn log_topology_plan(m: Mode, topo: &CpuTopology, ccd: &CcdTopology, pools: HybridPoolsPolicy) {
    let mut siblings = BTreeMap::new();
    for cpu in query_system_cpu_sets() {
        siblings
            .entry((cpu.group, cpu.core_index))
            .or_insert_with(Vec::new)
            .push((cpu.logical_processor, cpu.id, cpu.efficiency_class, cpu.last_level_cache));
    }
    let hybrid = m == Mode::Hybrid && topo.is_hybrid;
    let bound = bound_to();
    let frame_cache = frame_cache_mask();
    let affinity = hybrid.then(title_affinity_mode);
    let (thread_mask_action, group_mask_action) = match affinity {
        Some(TitleAffinityMode::Keep) => ("pass through", "pass through"),
        Some(TitleAffinityMode::Free) => ("ignore", "ignore"),
        Some(TitleAffinityMode::Remap) => ("hybrid pool remap", "group 0 hybrid pool remap"),
        None if affinity_mask_all_modes_enabled() && m == Mode::Title => {
            ("translate console cores", "translate console cores")
        }
        None if affinity_mask_all_modes_enabled() => ("ignore", "ignore"),
        None if m == Mode::Title => ("pass through", "translate console cores"),
        None if bound.is_some() => ("ignore", "ignore"),
        None => ("pass through", "ignore"),
    };
    let single_pin_map = (affinity == Some(TitleAffinityMode::Remap)).then(|| {
        (0..CONSOLE_PROCESSORS)
            .map(|bit| plan_hybrid_affinity(topo, 1 << bit, pools, TitlePoolRole::SingleCorePin))
            .collect::<Vec<_>>()
    });
    let pool_examples = (affinity == Some(TitleAffinityMode::Remap)).then(|| {
        [CONSOLE_MASK_RECORDING_WORKERS, CONSOLE_MASK_JOB_WORKERS, 0x3f00].map(|mask| {
            (mask, plan_hybrid_affinity(topo, mask, pools, TitlePoolRole::FrameCritical),
             plan_hybrid_affinity(topo, mask, pools, TitlePoolRole::Background))
        })
    });
    tracing::info!(
        mode = ?m,
        process_mask = ?process_affinity_mask(),
        smt_cores = ?(!siblings.is_empty()).then(|| siblings.values().filter(|lps| lps.len() > 1).count()),
        cores_group_core_to_lp_set_class_llc = ?siblings,
        p_sets = ?topo.p_core_sets, e_sets = ?topo.e_core_sets, lpe_sets = ?topo.lpe_core_sets,
        group0_l3_bytes_mask = ?l3_caches(),
        inferred_multi_ccd = ccd.is_dual_ccd, asymmetric_l3 = ccd.asymmetric_l3,
        group0_ccd_masks = ?[ccd.ccd0_mask, ccd.ccd1_mask],
        title_and_frame_hard_mask = ?bound,
        frame_and_recording_first_choice_mask = ?frame_cache,
        title_create_soft_sets = ?hybrid.then(|| hybrid_create_thread_sets(topo, pools)),
        title_entry_soft_sets = ?hybrid.then_some(&topo.p_core_sets),
        frame_fallback_soft_sets = ?hybrid.then(|| frame_sets_with_room(topo, pools, frame_room())),
        background_and_compile_watcher_soft_sets = ?background_offload_sets(),
        thread_mask_action, group_mask_action, hybrid_pool_policy = ?pools,
        title_console_core_masks = ?(m == Mode::Title).then(host_cores),
        single_pin_plans_before_process_clamp = ?single_pin_map,
        pool_mask_critical_background_before_process_clamp = ?pool_examples,
        "CPU topology and placement plan (XIAOHU_DIAG_TOPOLOGY)"
    );
}

/// Processors the game keeps busy while walking with frame generation
/// (9.0 to 9.3 measured on a 16-thread processor), rounded up.
const BUSY_PROCESSORS: usize = 10;

/// In [`Mode::Fast`] on a hybrid processor whose fast cores have fewer
/// processors than the game keeps busy: how many they have, and how
/// many the P- and compute-tile E-cores have together. Every title and frame
/// thread is held to the first number while the rest can only take
/// background work.
fn tight_fast_cores(m: Mode, topo: &CpuTopology) -> Option<(usize, usize)> {
    let fast = topo.p_core_lps.len();
    (m == Mode::Fast && topo.is_hybrid && fast > 0 && fast < BUSY_PROCESSORS)
        .then(|| (fast, fast + topo.e_core_lps.len()))
}

/// The processors the title's job and background threads may use in
/// [`Mode::Fast`] where [`tight_fast_cores`] finds the fast cores short: those
/// and the compute-tile E-cores, never LP-E.
fn job_room_for(m: Mode, topo: &CpuTopology) -> Option<usize> {
    let (fast, all) = tight_fast_cores(m, topo)?;
    (all > fast).then(|| lp_mask(&topo.p_core_lps) | lp_mask(&topo.e_core_lps))
}

/// [`job_room_for`] on this host, inside the process's processors, with
/// `XIAOHU_HYBRID_JOB_ROOM` (alias `VICTORY_HYBRID_JOB_ROOM`, default off until
/// a player with such a processor has tried it); `None` where nothing is bound
/// or nothing would be won.
fn job_room() -> Option<usize> {
    static ROOM: OnceLock<Option<usize>> = OnceLock::new();
    *ROOM.get_or_init(|| {
        let bound = bound_to()?;
        if !xiaohu_core::switch::on_either("XIAOHU_HYBRID_JOB_ROOM", "VICTORY_HYBRID_JOB_ROOM") {
            return None;
        }
        let room = (job_room_for(mode(), topology())? & process_affinity_mask()?) | bound;
        (room != bound).then_some(room)
    })
}

/// Whether a title thread that asks for the console processors `mask` at
/// Windows' `priority` may leave the fast cores: the job pool, and what runs
/// below normal (streaming, films, navigation). All others keep to them, with
/// fewer threads beside them: the recording threads, one of which carries most
/// of a frame; render and any other that asks for no processor in particular;
/// and the time-critical ones, which are the update thread, the title's submit
/// thread and its sound. On a slow core a time-critical thread would only find
/// an idle processor sooner and then take twice as long.
///
/// With eight `processors` the job pool's mask reads the same as "any", which
/// render asks too, so there only the threads below normal may leave.
fn may_leave_fast_cores(mask: usize, priority: Option<i32>, processors: usize) -> bool {
    const TIME_CRITICAL: i32 = 15;
    let job_pool = mask == CONSOLE_MASK_JOB_WORKERS && title_mask_of_all(processors) != mask;
    priority.is_some_and(|p| p < 0 || (job_pool && p < TIME_CRITICAL))
}

/// Gives `thread`, bound to the fast cores when it was made, the processors of
/// [`job_room`] if it [`may_leave_fast_cores`]. The title sets a new thread's
/// priority before it asks for its processors `mask`, and both before it runs.
fn give_job_room(thread: *mut c_void, mask: usize) {
    let Some(room) = job_room() else { return };
    let priority = get_thread_priority_fn().map(|f| f(thread)).filter(|&p| p != i32::MAX);
    if !may_leave_fast_cores(mask, priority, topology().logical_count) {
        return;
    }
    let set = host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize);
    let accepted = set(thread, room) != 0;
    static SAID: Mutex<BTreeSet<usize>> = Mutex::new(BTreeSet::new());
    if SAID.lock().unwrap_or_else(|e| e.into_inner()).insert(mask) {
        tracing::info!(
            console = listed(mask as u64),
            host = listed(room as u64),
            accepted,
            "thread placement: a job or background thread of the title may use the slow cores too"
        );
    }
}

/// Reads the mode and, in [`Mode::Fast`] or [`Mode::Hybrid`], configures
/// processor placement and registers the layer's frame-thread hook. Called
/// once, before any title code runs.
pub fn start() {
    let m = mode();
    let topo = topology();
    let ccd = ccd_topology();
    let offload_enabled = e_core_offload_enabled();
    let offload_sets = background_offload_sets();
    let pools_policy = hybrid_pools_policy();
    static LOGGED: Once = Once::new();
    LOGGED.call_once(|| {
        if xiaohu_core::switch::on("XIAOHU_CRITICAL_IDEALS")
            && let Some(allowed) = process_affinity_mask()
            && let Some(ideals) = critical_ideals(&query_system_cpu_sets(), allowed)
        {
            let _ = xiaohu_gpu::critical_ideal_retry();
            let _ = CRITICAL_IDEALS.set(ideals);
            tracing::info!(render_lp = ideals[0], simulation_lp = ideals[1], "selected critical frame ideal processors");
        }
        if topo.is_hybrid && topo.p_core_physical_count > 0 {
            xiaohu_core::threads::set_hybrid_fast_cores(topo.p_core_physical_count);
            xiaohu_core::threads::set_hybrid_fast_processors(topo.p_core_lps.len());
        }
        xiaohu_core::threads::set_background_hint(hint_background_worker);
        xiaohu_core::few_cores::set_frame_processors(|| bound_to().map(|mask| mask.count_ones() as usize));
        tracing::info!(
            mode = ?m,
            frame_cache_requested = xiaohu_core::switch::on("XIAOHU_FRAME_CACHE"),
            frame_cache_mask = ?frame_cache_mask(),
            hybrid = topo.is_hybrid,
            p_cores = topo.p_core_physical_count,
            e_cores = topo.e_core_physical_count,
            lpe_cores = topo.lpe_core_physical_count,
            fast_processors = topo.p_core_sets.len(),
            dual_ccd = ccd.is_dual_ccd,
            asymmetric_l3 = ccd.asymmetric_l3,
            hybrid_pcore = hybrid_pcore_enabled(),
            hybrid_pools = ?pools_policy,
            x3d_ccd_pin = x3d_ccd_pin_enabled(),
            symmetric_ccd_pin = symmetric_ccd_pin_enabled(),
            e_core_offload = offload_enabled,
            offload_sets = offload_sets.map_or(0, |s| s.len()),
            "Xiaohu thread placement initialized"
        );
        if let Some((fast, all)) = tight_fast_cores(m, topo) {
            if job_room().is_some() {
                tracing::info!(
                    fast,
                    all,
                    "thread placement: few fast cores, so the title's job and background threads may use the slow \
                     ones too; its other threads stay on the fast ones (XIAOHU_HYBRID_JOB_ROOM)"
                );
            } else {
                tracing::info!(
                    fast,
                    all,
                    busy = BUSY_PROCESSORS,
                    "thread placement: the game's threads are held to the fast cores, which have fewer processors \
                     than the game can keep busy; to try the slow cores for its job threads: XIAOHU_HYBRID_JOB_ROOM=1"
                );
            }
        }
        if xiaohu_gpu::diag_topology() {
            log_topology_plan(m, topo, ccd, pools_policy);
        }
        if let Some(sets) = offload_sets {
            spawn_runtime_compile_watcher(sets);
        }
        // Where these threads are steered already (above), `quarter` adds nothing.
        if driver_bg() != DriverBg::Quarter || offload_sets.is_none() {
            spawn_driver_bg_watcher(driver_bg());
        }
    });
    if m == Mode::Hybrid && topo.is_hybrid {
        tracing::info!(
            p_lps = ?topo.p_core_lps,
            e_lps = ?topo.e_core_lps,
            lpe_lps = ?topo.lpe_core_lps,
            frame_room = frame_room(),
            title_affinity = ?title_affinity_mode(),
            hybrid_pools = ?pools_policy,
            pool_room = ?pool_room(),
            pin_room = pin_room(),
            "thread placement: Intel hybrid P-core/E-core soft CpuSet placement active (LP-E excluded)"
        );
        place_texture_threads();
        if hybrid_workers_requested() {
            xiaohu_gpu::list::on_translation_thread(frame_thread);
        }
        xiaohu_gpu::on_frame_thread(frame_thread);
        #[cfg(feature = "diagnostics")]
        xiaohu_gpu::on_report(report);
        return;
    }
    if bound_to().is_some() || frame_cache_mask().is_some() {
        place_texture_threads();
        xiaohu_gpu::on_frame_thread(frame_thread);
        #[cfg(feature = "diagnostics")]
        xiaohu_gpu::on_report(report);
    }
}

/// Current process affinity mask (group 0), queried once on demand.
fn process_affinity_masks() -> Option<(usize, usize)> {
    let process = host!("kernel32.dll", "GetCurrentProcess": extern "system" fn() -> *mut c_void)();
    let get = host!("kernel32.dll", "GetProcessAffinityMask": extern "system" fn(*mut c_void, *mut usize, *mut usize) -> i32);
    let (mut allowed, mut system) = (0usize, 0usize);
    if get(process, &mut allowed, &mut system) == 0 {
        return None;
    }
    Some((allowed, system))
}

fn process_affinity_mask() -> Option<usize> {
    process_affinity_masks().map(|(allowed, _)| allowed)
}

/// The processors the title's threads and the layer's frame threads are
/// bound to (the module's text): in [`Mode::Fast`] the host's better cores
/// within the process's processors, where they are fewer than those;
/// otherwise none, and nothing is bound with hard affinity.
fn bound_to() -> Option<usize> {
    static BOUND: OnceLock<Option<usize>> = OnceLock::new();
    *BOUND.get_or_init(|| if mode() == Mode::Fast { chosen() } else { None })
}

/// `best`, or the first L3 group where the X3D pin holds (`pin`) and `best`
/// does not narrow the process's processors already.
fn with_x3d_ccd_pin(best: Option<u64>, ccd: &CcdTopology, pin: bool, allowed: u64) -> Option<u64> {
    let narrows = best.is_some_and(|b| {
        let w = b & allowed;
        w != 0 && w != allowed
    });
    if pin && !narrows { Some(ccd.ccd0_mask) } else { best }
}

fn chosen() -> Option<usize> {
    let Some((allowed, system)) = process_affinity_masks() else {
        tracing::warn!("thread placement: the host would not say the process's processors; nothing is bound");
        return None;
    };
    let placement = better(system as u64);
    // Under VBS/HVCI or BIOS configs where dual-CCD L3 sizes read as equal,
    // honor `VICTORY_X3D_CCD_PIN=1` by targeting CCD0.
    let ccd = ccd_topology();
    let pin = x3d_ccd_pin_fits(x3d_ccd_pin(), ccd);
    if x3d_ccd_pin_enabled() && ccd.is_dual_ccd && !ccd.asymmetric_l3 && !pin {
        tracing::info!(
            first_group = listed(ccd.ccd0_mask),
            other_groups = listed(ccd.ccd1_mask),
            "thread placement: this processor's core groups are smaller than the console's 14 processors, so the \
             game is not held to one of them (XIAOHU_X3D_CCD_PIN=always holds it to the first)"
        );
    }
    let best = with_x3d_ccd_pin(placement.as_ref().map(|p| p.title), ccd, pin, allowed as u64);
    let Some(better) = best else {
        tracing::info!("thread placement: the host does not describe its cores in one group; nothing is bound");
        return None;
    };
    // (Inside what the process was started with.)
    let wanted = better & allowed as u64;
    if wanted == 0 || wanted == allowed as u64 {
        tracing::info!(
            processors = listed(allowed as u64),
            "thread placement: the host's cores are all alike to the process; nothing is bound"
        );
        return None;
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    if let Some(p) = &placement
        && allowed == system
        && p.preload_large != 0
    {
        xiaohu_gpu::set_preload_cores(
            system,
            p.preload_large as usize,
            p.preload_small as usize,
        );
    }
    tracing::info!(
        bound = listed(wanted),
        free = listed(allowed as u64),
        "thread placement: the title's threads and the layer's frame threads are bound to the host's better cores \
         as each starts; every other thread (pipeline compiles, the layer's writers, storage and XMA, the host \
         libraries' threads) runs on all of the process's processors"
    );
    Some(wanted as usize)
}

/// Whose a bound thread is.
#[derive(Clone, Copy)]
enum Side {
    Title,
    Layer,
}

/// Threads bound so far: the title's, the layer's frame threads; and binds
/// the host refused.
static BOUND_THREADS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Binds `thread` to [`bound_to`]'s processors, if any.
fn bind(thread: *mut c_void, side: Side) {
    let Some(mask) = bound_to() else { return };
    let set = host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize);
    if set(thread, mask) == 0 {
        if BOUND_THREADS[2].fetch_add(1, Relaxed) == 0 {
            tracing::warn!(
                error = %std::io::Error::last_os_error(),
                "thread placement: the host refused to bind a thread; it runs on all of the process's processors"
            );
        }
        return;
    }
    BOUND_THREADS[side as usize].fetch_add(1, Relaxed);
}

fn current_thread() -> *mut c_void {
    host!("kernel32.dll", "GetCurrentThread": extern "system" fn() -> *mut c_void)()
}

/// MXCSR's flush-to-zero (results, bit 15) and denormals-are-zero (inputs, bit 6) flags.
#[cfg(target_arch = "x86_64")]
const FTZ_DAZ: u32 = 0x8000 | 0x0040;

/// Whether title and audio threads enable MXCSR `FTZ|DAZ`: on by default,
/// disabled only when `VICTORY_DENORMALS=keep` or `XIAOHU_DENORMALS=keep`.
fn flush_denormals() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let keep = std::env::var("XIAOHU_DENORMALS")
            .or_else(|_| std::env::var("VICTORY_DENORMALS"))
            .is_ok_and(|v| v.trim().eq_ignore_ascii_case("keep"));
        tracing::info!(
            flush = !keep,
            "title threads: denormal floats flushed to zero as on the console \
             (VICTORY_DENORMALS=keep / XIAOHU_DENORMALS=keep turns it off)"
        );
        !keep
    })
}

/// Enables x86-64 MXCSR flush-to-zero (`FTZ`) and denormals-are-zero (`DAZ`)
/// (`0x8040`) on the calling thread while preserving all other MXCSR bits.
///
/// The console runs title code with both bits set; Windows starts threads with
/// both off, causing 10–100x microcode stalls when decaying audio/reverb tails
/// enter the subnormal range.
pub fn enable_ftz_daz() {
    if !flush_denormals() {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    {
        let mut csr = 0u32;
        // SAFETY: reads and writes this thread's SSE control word; only the
        // FTZ and DAZ bits (`0x8040`) are set, preserving all other bits.
        unsafe {
            std::arch::asm!("stmxcsr [{}]", in(reg) &raw mut csr, options(nostack));
            csr |= FTZ_DAZ;
            std::arch::asm!("ldmxcsr [{}]", in(reg) &raw const csr, options(nostack));
        }
    }
}

/// Captures the caller's SSE rounding and denormal control bits (MXCSR) so
/// offloaded audio workers produce bit-identical floating-point PCM.
pub(super) fn audio_float_mode() -> u32 {
    #[cfg(target_arch = "x86_64")]
    {
        let mut mode = 0u32;
        // SAFETY: reads this thread's SSE control word into a local variable.
        unsafe {
            std::arch::asm!("stmxcsr [{}]", in(reg) &raw mut mode, options(nostack));
        }
        mode
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        0
    }
}

/// Restores an MXCSR value previously captured by [`audio_float_mode`].
pub(super) fn apply_audio_float_mode(mode: u32) {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: restores a valid SSE control word captured on the submitting thread.
    unsafe {
        std::arch::asm!("ldmxcsr [{}]", in(reg) &raw const mode, options(nostack));
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = mode;
}

/// A title thread's start routine and parameter, passed through [`title_start`].
struct Start {
    start: extern "system" fn(*mut c_void) -> u32,
    parameter: *mut c_void,
}

/// Trampoline for title threads created via [`CreateThread`]: enables MXCSR
/// `FTZ|DAZ` on the new thread before invoking the title's own start routine.
extern "system" fn title_start(start: *mut c_void) -> u32 {
    // SAFETY: created by `CreateThread` with `Box::into_raw` for this thread alone.
    let Start { start, parameter } = *unsafe { Box::from_raw(start.cast::<Start>()) };
    let tid = current_thread_id();
    register_protected_tid(tid);
    xiaohu_gpu::hitch_note_guest_thread(tid);
    crate::runtime::disable_current_thread_ecoqos();
    xiaohu_core::threads::promote_pending_critical_thread(tid);
    enable_ftz_daz();
    start(parameter)
}

/// Binds the calling thread, one that runs title code, where the title's
/// threads run (the module's text) and enables console float mode
/// ([`enable_ftz_daz`]). Called first by such a thread.
pub fn title_thread() {
    let tid = current_thread_id();
    register_protected_tid(tid);
    xiaohu_gpu::hitch_note_guest_thread(tid);
    crate::runtime::disable_current_thread_ecoqos();
    enable_ftz_daz();
    if mode() == Mode::Hybrid {
        let topo = topology();
        if topo.is_hybrid && apply_selected_cpu_sets(current_thread(), &topo.p_core_sets) {
            BOUND_THREADS[Side::Title as usize].fetch_add(1, Relaxed);
        }
        return;
    }
    bind(current_thread(), Side::Title);
}

/// [`title_thread`] for a thread of the layer's that does a frame's work
/// (`xiaohu_gpu::on_frame_thread`).
fn frame_thread() {
    register_protected_tid(current_thread_id());
    crate::runtime::disable_current_thread_ecoqos();
    if let Some(mask) = frame_cache_mask() {
        let set = host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize);
        if set(current_thread(), mask) != 0 {
            BOUND_THREADS[Side::Layer as usize].fetch_add(1, Relaxed);
            return;
        }
    }
    if mode() == Mode::Hybrid {
        let topo = topology();
        if topo.is_hybrid {
            let target = frame_sets_with_room(topo, hybrid_pools_policy(), frame_room());
            if apply_selected_cpu_sets(current_thread(), target) {
                BOUND_THREADS[Side::Layer as usize].fetch_add(1, Relaxed);
            }
        }
        return;
    }
    bind(current_thread(), Side::Layer);
}

/// With [`texture_room`], and only where [`frame_thread`] would place them.
fn place_texture_threads() {
    if texture_room() {
        tracing::info!("thread placement: texture workers may use every core but low-power ones (XIAOHU_TEX_WORKER_ROOM)");
        xiaohu_gpu::on_texture_thread(texture_thread);
    }
}

/// [`frame_thread`] for a texture worker with [`texture_room`]: bound nowhere.
fn texture_thread() {
    register_protected_tid(current_thread_id());
    crate::runtime::disable_current_thread_ecoqos();
    if let Some(sets) = texture_room_sets(topology()) {
        let _ = apply_selected_cpu_sets(current_thread(), sets);
    }
}

/// The report's line, when threads were bound since the last one.
#[cfg(feature = "diagnostics")]
fn report() {
    static SAID: Mutex<[u64; 3]> = Mutex::new([0; 3]);
    let now: [u64; 3] = std::array::from_fn(|i| BOUND_THREADS[i].load(Relaxed));
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if *said == now {
        return;
    }
    *said = now;
    tracing::debug!(
        "thread placement: bound to the better cores so far: {} title threads, {} of the layer's frame threads; \
         {} binds refused",
        now[0],
        now[1],
        now[2]
    );
}

/// `CREATE_SUSPENDED`.
const CREATE_SUSPENDED: u32 = 4;
const ERROR_OPERATION_ABORTED: u32 = 995;

fn resume_created_thread(
    thread: *mut c_void,
    flags: u32,
    resume: impl FnOnce(*mut c_void) -> u32,
    terminate: impl FnOnce(*mut c_void),
    close: impl FnOnce(*mut c_void),
) -> bool {
    if flags & CREATE_SUSPENDED != 0 {
        return true;
    }
    if resume(thread) == u32::MAX {
        terminate(thread);
        close(thread);
        false
    } else {
        true
    }
}

/// A title image's new thread, bound where the title's threads run (the
/// module's text) before it runs: created suspended, bound, then let go
/// unless the title asked for it suspended.
pub extern "system" fn CreateThread(
    attributes: *const c_void,
    stack: usize,
    start: *const c_void,
    parameter: *mut c_void,
    flags: u32,
    id: *mut u32,
) -> *mut c_void {
    let create = host!("kernel32.dll", "CreateThread": extern "system" fn(*const c_void, usize, *const c_void, *mut c_void, u32, *mut u32) -> *mut c_void);
    // Run title threads through `title_start`, whatever `XIAOHU_DENORMALS`
    // says: it does more than the float mode, and that asks for itself.
    let (start, parameter, wrapped) = if !start.is_null() {
        // SAFETY: the title passes a thread start routine.
        let routine = unsafe {
            std::mem::transmute::<*const c_void, extern "system" fn(*mut c_void) -> u32>(start)
        };
        let wrapped = Box::into_raw(Box::new(Start {
            start: routine,
            parameter,
        }));
        (
            title_start as *const c_void,
            wrapped.cast::<c_void>(),
            Some(wrapped),
        )
    } else {
        (start, parameter, None)
    };
    let free_if_not_made = |thread: *mut c_void| {
        if thread.is_null()
            && let Some(wrapped) = wrapped
        {
            // SAFETY: no thread was created to take ownership of `wrapped`.
            drop(unsafe { Box::from_raw(wrapped) });
        }
        thread
    };
    if mode() == Mode::Hybrid {
        let topo = topology();
        let sets = hybrid_create_thread_sets(topo, hybrid_pools_policy());
        if !topo.is_hybrid || sets.is_empty() {
            let thread = free_if_not_made(create(attributes, stack, start, parameter, flags, id));
            register_protected_tid(thread_id_of(thread));
            return thread;
        }
        let thread = free_if_not_made(create(
            attributes,
            stack,
            start,
            parameter,
            flags | CREATE_SUSPENDED,
            id,
        ));
        if thread.is_null() {
            return thread;
        }
        register_protected_tid(thread_id_of(thread));
        // Softly keep title threads on the compute tile (legacy) or softly
        // prefer P-cores (`pcore-first` / `soft`, excluding ultra-slow LP-E).
        if apply_selected_cpu_sets(thread, sets) {
            BOUND_THREADS[Side::Title as usize].fetch_add(1, Relaxed);
        }
        let mut resume_error = 0;
        if !resume_created_thread(
            thread,
            flags,
            |thread| {
                let resumed = host!("kernel32.dll", "ResumeThread": extern "system" fn(*mut c_void) -> u32)(thread);
                if resumed == u32::MAX {
                    resume_error = host!("kernel32.dll", "GetLastError": extern "system" fn() -> u32)();
                }
                resumed
            },
            |thread| {
                let terminate = host!("kernel32.dll", "TerminateThread": extern "system" fn(*mut c_void, u32) -> i32);
                if terminate(thread, ERROR_OPERATION_ABORTED) == 0 {
                    let error = host!("kernel32.dll", "GetLastError": extern "system" fn() -> u32)();
                    tracing::warn!(error, "thread placement: TerminateThread failed after ResumeThread failure");
                }
            },
            |thread| {
                host!("kernel32.dll", "CloseHandle": extern "system" fn(*mut c_void) -> i32)(thread);
            },
        ) {
            tracing::warn!(error = resume_error, "thread placement: ResumeThread failed; aborting title thread creation");
            host!("kernel32.dll", "SetLastError": extern "system" fn(u32))(resume_error);
            return std::ptr::null_mut();
        }
        return thread;
    }
    if bound_to().is_none() {
        let thread = free_if_not_made(create(attributes, stack, start, parameter, flags, id));
        register_protected_tid(thread_id_of(thread));
        return thread;
    }
    let thread = free_if_not_made(create(
        attributes,
        stack,
        start,
        parameter,
        flags | CREATE_SUSPENDED,
        id,
    ));
    if thread.is_null() {
        return thread;
    }
    register_protected_tid(thread_id_of(thread));
    bind(thread, Side::Title);
    let mut resume_error = 0;
    if !resume_created_thread(
        thread,
        flags,
        |thread| {
            let resumed = host!("kernel32.dll", "ResumeThread": extern "system" fn(*mut c_void) -> u32)(thread);
            if resumed == u32::MAX {
                resume_error = host!("kernel32.dll", "GetLastError": extern "system" fn() -> u32)();
            }
            resumed
        },
        |thread| {
            let terminate = host!("kernel32.dll", "TerminateThread": extern "system" fn(*mut c_void, u32) -> i32);
            if terminate(thread, ERROR_OPERATION_ABORTED) == 0 {
                let error = host!("kernel32.dll", "GetLastError": extern "system" fn() -> u32)();
                tracing::warn!(error, "thread placement: TerminateThread failed after ResumeThread failure");
            }
        },
        |thread| {
            host!("kernel32.dll", "CloseHandle": extern "system" fn(*mut c_void) -> i32)(thread);
        },
    ) {
        tracing::warn!(error = resume_error, "thread placement: ResumeThread failed; aborting title thread creation");
        host!("kernel32.dll", "SetLastError": extern "system" fn(u32))(resume_error);
        return std::ptr::null_mut();
    }
    thread
}

/// Clamps a remapped affinity mask against the process's allowed affinity mask
/// so `SetThreadGroupAffinity` / `SetThreadAffinityMask` never fails with
/// `ERROR_INVALID_PARAMETER` if the process was started with a restricted mask.
fn clamp_to_process(mask: usize) -> usize {
    match process_affinity_mask() {
        Some(allowed) if (mask & allowed) != 0 => mask & allowed,
        _ => mask,
    }
}

fn parse_affinity_mask_all_modes(raw: Option<&str>) -> bool {
    match raw.map(str::trim) {
        Some(v)
            if v == "1"
                || v.eq_ignore_ascii_case("true")
                || v.eq_ignore_ascii_case("on")
                || v.eq_ignore_ascii_case("yes") =>
        {
            true
        }
        _ => false,
    }
}

/// Opt-in switch (`XIAOHU_AFFINITY_MASK_ALL_MODES=1` / `VICTORY_AFFINITY_MASK_ALL_MODES=1`,
/// default OFF) applying the all-mode `SetThreadAffinityMask` policy (drop non-zero masks
/// in `Fast`/`Free`, translate console masks in `Title`, pass `mask == 0` through, and return
/// the thread's live mask via `GetThreadGroupAffinity`). Off by default so uniform CPUs
/// (e.g. 8c/16t where `bound_to()` is `None`) keep passing `SetThreadAffinityMask` through.
fn affinity_mask_all_modes_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("XIAOHU_AFFINITY_MASK_ALL_MODES")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("VICTORY_AFFINITY_MASK_ALL_MODES")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            });
        parse_affinity_mask_all_modes(raw.as_deref())
    })
}

fn place_affinity_mask(
    mode: Mode,
    mask: usize,
    place_title: impl FnOnce(u64) -> Placed,
) -> Placed {
    if mask == 0 {
        return Placed::AsItIs;
    }
    match mode {
        Mode::Title => place_title(mask as u64),
        Mode::Fast | Mode::Hybrid | Mode::Free => Placed::Dropped,
    }
}

fn apply_affinity_mask(
    thread: *mut c_void,
    mask: usize,
    action: Placed,
    set: impl FnOnce(*mut c_void, usize) -> usize,
    current: impl FnOnce(*mut c_void) -> usize,
    note: impl FnOnce(u64, Option<u64>, bool),
) -> usize {
    match action {
        Placed::AsItIs => set(thread, mask),
        Placed::Host(host_mask) => {
            let previous = set(thread, host_mask as usize);
            note(mask as u64, Some(host_mask), previous != 0);
            previous
        }
        Placed::Dropped => {
            note(mask as u64, None, true);
            current(thread)
        }
    }
}

/// The mask `thread` currently runs on, as `SetThreadAffinityMask` would have
/// returned had it changed it (`0` if `thread` is not a valid thread handle).
fn current_thread_mask(thread: *mut c_void) -> usize {
    let get = host!("kernel32.dll", "GetThreadGroupAffinity": extern "system" fn(*mut c_void, *mut GroupAffinity) -> i32);
    let mut previous = GroupAffinity { mask: 0, group: 0, reserved: [0; 3] };
    if get(thread, &mut previous) == 0 { 0 } else { previous.mask }
}

/// A title image's mask for a thread: in [`Mode::Hybrid`] remapped onto
/// compute-tile cores when `remap` is active (honoring [`HybridPoolsPolicy`]);
/// with `XIAOHU_AFFINITY_MASK_ALL_MODES=1` dropped in [`Mode::Fast`] /
/// [`Mode::Free`] (returning the thread's live mask) and translated in
/// [`Mode::Title`] just like [`SetThreadGroupAffinity`]; by default in
/// [`Mode::Fast`] dropped only when `bound_to()` is set and passed through
/// otherwise.
fn note_affinity_critical_thread(thread: *mut c_void, mask: usize) {
    if !xiaohu_core::threads::critical_threads_enabled() {
        return;
    }
    let tier = if mask == CONSOLE_MASK_RECORDING_WORKERS {
        xiaohu_core::threads::CriticalTier::Recorder
    } else if mask == CONSOLE_MASK_JOB_WORKERS
        && title_mask_of_all(topology().logical_count) != mask
    {
        // (On a host with eight processors the title's "any processor" reads the same.)
        xiaohu_core::threads::CriticalTier::JobWorker
    } else {
        return;
    };
    let tid = thread_id_of(thread);
    if tid == 0 {
        return;
    }
    if tid == current_thread_id() {
        xiaohu_core::threads::promote_critical_thread(tier);
    } else {
        xiaohu_core::threads::note_pending_critical_tid(tid, tier);
    }
}

pub extern "system" fn SetThreadAffinityMask(thread: *mut c_void, mask: usize) -> usize {
    static SAID: Once = Once::new();
    note_affinity_critical_thread(thread, mask);
    let set = host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize);
    if mask == CONSOLE_MASK_RECORDING_WORKERS && let Some(target) = frame_cache_mask() {
        let previous = set(thread, target);
        if previous != 0 {
            return previous;
        }
    }
    if mode() == Mode::Hybrid {
        let topo = topology();
        if topo.is_hybrid {
            match title_affinity_mode() {
                TitleAffinityMode::Keep => return set(thread, mask),
                TitleAffinityMode::Free => {
                    return process_affinity_mask().unwrap_or(mask);
                }
                TitleAffinityMode::Remap => {
                    let policy = hybrid_pools_policy();
                    if policy == HybridPoolsPolicy::Legacy {
                        let m = if (mask != 0 && (mask as u64) >> CONSOLE_PROCESSORS == 0)
                            || (any_processor_heard() && any_processor_mask(topo, mask).is_some())
                        {
                            clamp_to_process(legacy_title_mask(topo, mask))
                        } else {
                            mask
                        };
                        return set(thread, m);
                    }
                    let role = if mask.count_ones() <= 1 {
                        TitlePoolRole::SingleCorePin
                    } else {
                        let (prio, desc) = query_thread_priority_and_desc(thread);
                        classify_title_pool(mask, prio, desc.as_deref())
                    };
                    let plan = plan_hybrid_affinity(topo, mask, policy, role);
                    let _ = apply_soft_cpu_set_target(thread, topo, plan.soft_target);
                    return match plan.hard_mask {
                        Some(mapped) => {
                            let clamped = clamp_to_process(mapped);
                            let prev = set(thread, clamped);
                            said_hybrid_pool(
                                mask as u64,
                                role,
                                policy,
                                Some(clamped as u64),
                                plan.soft_target,
                                prev != 0,
                            );
                            prev
                        }
                        None => {
                            said_hybrid_pool(
                                mask as u64,
                                role,
                                policy,
                                None,
                                plan.soft_target,
                                true,
                            );
                            process_affinity_mask().unwrap_or(mask)
                        }
                    };
                }
            }
        }
    }
    if affinity_mask_all_modes_enabled() {
        let action = place_affinity_mask(mode(), mask, placed);
        return apply_affinity_mask(thread, mask, action, |t, m| set(t, m), current_thread_mask, said);
    }
    match bound_to() {
        Some(bound) => {
            SAID.call_once(|| {
                tracing::debug!(
                    asked = listed(mask as u64),
                    "thread placement: a title image places a thread with SetThreadAffinityMask; not passed on"
                )
            });
            bound
        }
        None => set(thread, mask),
    }
}

fn select_physical_cores(found: &[(u8, u64)]) -> Result<[u64; CONSOLE_PROCESSORS], NoCores> {
    // On a host with two kinds of core, the faster kind (the higher class).
    let fastest = found.iter().map(|core| core.0).max().ok_or(NoCores::NotTold)?;
    let mut masks: Vec<u64> = found
        .iter()
        .filter(|core| core.0 == fastest && core.1 != 0)
        .map(|core| core.1)
        .collect();
    masks.sort_unstable_by_key(|mask| mask.trailing_zeros());
    if masks.len() < CONSOLE_PROCESSORS {
        return Err(NoCores::Few(masks.len()));
    }
    Ok(std::array::from_fn(|k| masks[k]))
}

fn host_cores() -> Result<[u64; CONSOLE_PROCESSORS], NoCores> {
    let found = classed_cores()?;
    select_physical_cores(&found)
}

/// The processors of `mask` as text: "8-12", "0-7, 13".
fn listed(mask: u64) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut n = 0;
    while n < 64 {
        if mask >> n & 1 == 0 {
            n += 1;
            continue;
        }
        let first = n;
        while n < 64 && mask >> n & 1 == 1 {
            n += 1;
        }
        out.push(if n - 1 == first { format!("{first}") } else { format!("{first}-{}", n - 1) });
    }
    out.join(", ")
}

/// What the layer does with a mask the title places a thread with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Placed {
    /// A mask of console processors, in [`Mode::Title`]: these host processors.
    Host(u64),
    /// Not passed on: in [`Mode::Fast`], [`Mode::Hybrid`], [`Mode::Free`], or in
    /// [`Mode::Title`] when the host has no core for each console processor.
    Dropped,
    /// Passed to the host as it is: `mask == 0`, or in [`Mode::Title`] a mask
    /// naming processors past the console's (the title's mask of "all", built
    /// from the host's own count).
    AsItIs,
}

fn unpack_console_mask(
    cores: &Result<[u64; CONSOLE_PROCESSORS], NoCores>,
    mask: u64,
) -> Placed {
    if mask == 0 || mask >> CONSOLE_PROCESSORS != 0 {
        return Placed::AsItIs;
    }
    match cores {
        Ok(cores) => Placed::Host(
            (0..CONSOLE_PROCESSORS)
                .filter(|k| mask >> k & 1 == 1)
                .fold(0, |host, k| host | cores[k]),
        ),
        Err(_) => Placed::Dropped,
    }
}

fn placed(mask: u64) -> Placed {
    unpack_console_mask(cores(), mask)
}

/// Says each mask of console processors the title places threads with once,
/// with what became of it.
fn said(mask: u64, host: Option<u64>, done: bool) {
    static SAID: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.contains(&mask) {
        return;
    }
    said.push(mask);
    match host {
        Some(host) => tracing::debug!(
            console = listed(mask),
            host = listed(host),
            accepted = done,
            "thread placement: the title places a thread on console processors; it runs on the host's"
        ),
        None => tracing::debug!(console = listed(mask), "thread placement: the title places a thread on console processors; not passed on"),
    }
}

/// The title's placement of a thread: not passed on, remapped for hybrid
/// P-core/E-core CPUs, or translated from the console's processors to the
/// host's, by the mode (the module's text).
pub extern "system" fn SetThreadGroupAffinity(
    thread: *mut c_void,
    affinity: *const GroupAffinity,
    previous: *mut GroupAffinity,
) -> i32 {
    let set = host!("kernel32.dll", "SetThreadGroupAffinity": extern "system" fn(*mut c_void, *const GroupAffinity, *mut GroupAffinity) -> i32);
    if affinity.is_null() {
        return set(thread, affinity, previous);
    }
    // SAFETY: the title passes a `GROUP_AFFINITY`.
    let mut asked = unsafe { affinity.read_unaligned() };
    if asked.group == 0 {
        note_affinity_critical_thread(thread, asked.mask);
    }
    if asked.group == 0 && asked.mask == CONSOLE_MASK_RECORDING_WORKERS
        && let Some(mask) = frame_cache_mask()
    {
        let local = GroupAffinity { mask, ..asked };
        let done = set(thread, &local, previous);
        if done != 0 {
            return done;
        }
    }
    if mode() == Mode::Hybrid {
        let topo = topology();
        if topo.is_hybrid {
            return match title_affinity_mode() {
                TitleAffinityMode::Keep => set(thread, affinity, previous),
                TitleAffinityMode::Free => {
                    said(asked.mask as u64, None, true);
                    if previous.is_null() {
                        return 1;
                    }
                    let get = host!("kernel32.dll", "GetThreadGroupAffinity": extern "system" fn(*mut c_void, *mut GroupAffinity) -> i32);
                    get(thread, previous)
                }
                TitleAffinityMode::Remap => {
                    if asked.group == 0 {
                        let raw = asked.mask;
                        let policy = hybrid_pools_policy();
                        if policy == HybridPoolsPolicy::Legacy {
                            let mapped =
                                clamp_to_process(legacy_title_mask(topo, raw));
                            if mapped != 0 && mapped != raw {
                                asked.mask = mapped;
                            }
                            let done = set(thread, &asked, previous);
                            said(raw as u64, Some(asked.mask as u64), done != 0);
                            return done;
                        }
                        // (Not for `legacy`: 0 leaves the thread every core there, which
                        // is right, and the whole mask would go through the console remap.)
                        let raw = mended_any_mask(raw).unwrap_or(raw);
                        let role = if raw.count_ones() <= 1 {
                            TitlePoolRole::SingleCorePin
                        } else {
                            let (prio, desc) = query_thread_priority_and_desc(thread);
                            classify_title_pool(raw, prio, desc.as_deref())
                        };
                        let plan = plan_hybrid_affinity(topo, raw, policy, role);
                        let _ = apply_soft_cpu_set_target(thread, topo, plan.soft_target);
                        match plan.hard_mask {
                            Some(mapped) => {
                                let clamped = clamp_to_process(mapped);
                                if clamped != 0 {
                                    asked.mask = clamped;
                                }
                                let done = set(thread, &asked, previous);
                                said_hybrid_pool(
                                    raw as u64,
                                    role,
                                    policy,
                                    Some(asked.mask as u64),
                                    plan.soft_target,
                                    done != 0,
                                );
                                done
                            }
                            None => {
                                said_hybrid_pool(
                                    raw as u64,
                                    role,
                                    policy,
                                    None,
                                    plan.soft_target,
                                    true,
                                );
                                if previous.is_null() {
                                    return 1;
                                }
                                let get = host!("kernel32.dll", "GetThreadGroupAffinity": extern "system" fn(*mut c_void, *mut GroupAffinity) -> i32);
                                get(thread, previous)
                            }
                        }
                    } else {
                        set(thread, affinity, previous)
                    }
                }
            };
        }
    }
    // The title's "any processor" on a host with more than 32: `title` would
    // read it as the first few processors. (0 is passed on as it is.)
    if mode() == Mode::Title && asked.group == 0 && asked.mask != 0
        && let Some(all) = mended_any_mask(asked.mask)
    {
        let host = GroupAffinity { mask: clamp_to_process(all), ..asked };
        let done = set(thread, &host, previous);
        said(asked.mask as u64, Some(host.mask as u64), done != 0);
        return done;
    }
    let placed = if mode() == Mode::Title { placed(asked.mask as u64) } else { Placed::Dropped };
    match placed {
        Placed::AsItIs => set(thread, affinity, previous),
        Placed::Host(mask) => {
            // (The group as the title has it: it reads the thread's own
            // first, and the cores are all of group 0.)
            let host = GroupAffinity { mask: mask as usize, ..asked };
            let done = set(thread, &host, previous);
            said(asked.mask as u64, Some(mask), done != 0);
            done
        }
        Placed::Dropped => {
            said(asked.mask as u64, None, true);
            let done = if previous.is_null() {
                1
            } else {
                // What the thread has, as the call would have told it.
                let get = host!("kernel32.dll", "GetThreadGroupAffinity": extern "system" fn(*mut c_void, *mut GroupAffinity) -> i32);
                get(thread, previous)
            };
            if asked.group == 0 {
                give_job_room(thread, asked.mask);
            }
            done
        }
    }
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "placement",
        dlls: &[
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-processtopology-*",
            "api-ms-win-core-processthreads-*",
        ],
        exports: vec![
            hle_export!(SetThreadGroupAffinity),
            hle_export!(SetThreadAffinityMask),
            hle_export!(CreateThread),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_sets_are_said_as_processors_of_the_first_group() {
        let set = |id, group, logical_processor| CpuSetEntry {
            id,
            group,
            logical_processor,
            core_index: 0,
            last_level_cache: 0,
            efficiency_class: 0,
        };
        let entries = [set(256, 0, 0), set(257, 0, 1), set(258, 0, 5), set(320, 1, 2)];
        assert_eq!(processors_of_sets(&entries, &[256, 258, 320, 999]), 0b10_0001);
        assert_eq!(processors_of_sets(&entries, &[]), 0);
    }

    #[test]
    fn critical_ideals_retry_until_accepted() {
        let restricted = HintState::First.enter(true, || false);
        let widened = restricted.enter(true, || true);
        assert!(matches!(widened.enter(true, || panic!("already placed")), HintState::Done));

        let mut waiting = restricted.enter(true, || false);
        for _ in 0..63 {
            waiting = waiting.enter(true, || panic!("unexpected affinity query"));
        }
        assert!(matches!(waiting.enter(true, || true), HintState::Done));
        assert!(matches!(HintState::First.enter(false, || false), HintState::Done));
    }

    #[test]
    fn critical_ideals_apply_after_thread_mask_widens() {
        use windows_sys::Win32::System::SystemInformation::GROUP_AFFINITY;
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, GetThreadGroupAffinity, SetThreadAffinityMask, SetThreadIdealProcessor,
        };

        // The disposable thread owns all changes to affinity and ideal processor.
        std::thread::spawn(|| unsafe {
            let thread = GetCurrentThread();
            let mut affinity = GROUP_AFFINITY::default();
            assert_ne!(GetThreadGroupAffinity(thread, &mut affinity), 0);
            if affinity.Group != 0 || affinity.Mask.count_ones() < 2 {
                return;
            }
            let first = affinity.Mask.trailing_zeros();
            let narrow = 1usize << first;
            let target = (affinity.Mask & !narrow).trailing_zeros();
            let original = SetThreadAffinityMask(thread, narrow);
            assert_ne!(original, 0);
            assert_ne!(SetThreadIdealProcessor(thread, first), u32::MAX);
            let state = HintState::First.enter(true, || apply_critical_ideal(target as u8));
            assert!(matches!(state, HintState::Retry(0)));
            assert_ne!(SetThreadAffinityMask(thread, original), 0);
            let state = state.enter(true, || apply_critical_ideal(target as u8));
            assert!(matches!(state, HintState::Done));
            // The setter returns the previous ideal processor on success.
            assert_eq!(SetThreadIdealProcessor(thread, first), target);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn shared_l3_placement() {
        let zen = [(0, 3), (0, 12), (0, 48), (0, 192), (0, 768), (0, 3072)];
        let ccx = [(16, 0x3f), (16, 0xfc0)];
        assert_eq!(shared_l3_mask(&zen, &ccx, 0xfff), Some(0x3f));
        assert_eq!(shared_l3_mask(&zen, &ccx, 0xfc3), Some(0xfc0));
        assert_eq!(shared_l3_mask(&zen, &[(32, 0xfff)], 0xfff), None);
        assert_eq!(shared_l3_mask(&zen, &ccx, 0xc03), None);
        let hybrid = [(1, 3), (1, 12), (0, 16), (0, 32)];
        assert_eq!(shared_l3_mask(&hybrid, &[(24, 63)], 63), Some(15));
    }

    fn synthetic_ultra_9_185h_3tier() -> Vec<CpuSetEntry> {
        let mut out = Vec::with_capacity(22);
        for lp in 0..12u8 {
            out.push(CpuSetEntry {
                id: 256 + u32::from(lp),
                group: 0,
                logical_processor: lp,
                core_index: lp / 2,
                last_level_cache: 0,
                efficiency_class: 2,
            });
        }
        for e in 0..8u8 {
            let lp = 12 + e;
            out.push(CpuSetEntry {
                id: 256 + u32::from(lp),
                group: 0,
                logical_processor: lp,
                core_index: 6 + e,
                last_level_cache: 0,
                efficiency_class: 1,
            });
        }
        for lpe in 0..2u8 {
            let lp = 20 + lpe;
            out.push(CpuSetEntry {
                id: 256 + u32::from(lp),
                group: 0,
                logical_processor: lp,
                core_index: 14 + lpe,
                last_level_cache: 1,
                efficiency_class: 0,
            });
        }
        out
    }

    fn synthetic_i7_13700k() -> Vec<CpuSetEntry> {
        let mut out = Vec::with_capacity(24);
        for lp in 0..16u8 {
            out.push(CpuSetEntry {
                id: 256 + u32::from(lp),
                group: 0,
                logical_processor: lp,
                core_index: lp / 2,
                last_level_cache: 0,
                efficiency_class: 1,
            });
        }
        for e in 0..8u8 {
            let lp = 16 + e;
            out.push(CpuSetEntry {
                id: 256 + u32::from(lp),
                group: 0,
                logical_processor: lp,
                core_index: 8 + e,
                last_level_cache: 0,
                efficiency_class: 0,
            });
        }
        out
    }

    fn synthetic_i5_12600k() -> Vec<CpuSetEntry> {
        let mut out = Vec::with_capacity(16);
        for lp in 0..12u8 {
            out.push(CpuSetEntry {
                id: 256 + u32::from(lp),
                group: 0,
                logical_processor: lp,
                core_index: lp / 2,
                last_level_cache: 0,
                efficiency_class: 1,
            });
        }
        for e in 0..4u8 {
            let lp = 12 + e;
            out.push(CpuSetEntry {
                id: 256 + u32::from(lp),
                group: 0,
                logical_processor: lp,
                core_index: 6 + e,
                last_level_cache: 0,
                efficiency_class: 0,
            });
        }
        out
    }

    fn synthetic_i9_14900k() -> Vec<CpuSetEntry> {
        let mut out = Vec::with_capacity(32);
        for lp in 0..16u8 {
            out.push(CpuSetEntry {
                id: 256 + u32::from(lp),
                group: 0,
                logical_processor: lp,
                core_index: lp / 2,
                last_level_cache: 0,
                efficiency_class: 1,
            });
        }
        for e in 0..16u8 {
            let lp = 16 + e;
            out.push(CpuSetEntry {
                id: 256 + u32::from(lp),
                group: 0,
                logical_processor: lp,
                core_index: 8 + e,
                last_level_cache: 0,
                efficiency_class: 0,
            });
        }
        out
    }

    fn synthetic_ultra_7_265k() -> Vec<CpuSetEntry> {
        const FAST: [u8; 8] = [0, 1, 6, 7, 8, 9, 18, 19];
        (0..20u8)
            .map(|lp| CpuSetEntry {
                id: 256 + u32::from(lp),
                group: 0,
                logical_processor: lp,
                core_index: lp,
                last_level_cache: 0,
                efficiency_class: u8::from(FAST.contains(&lp)),
            })
            .collect()
    }

    fn synthetic_ryzen_9955hx3d() -> Vec<CpuSetEntry> {
        (0..32u8)
            .map(|lp| CpuSetEntry {
                id: 256 + u32::from(lp),
                group: 0,
                logical_processor: lp,
                core_index: lp / 2,
                last_level_cache: if lp < 16 { 0 } else { 16 },
                efficiency_class: 0,
            })
            .collect()
    }

    fn synthetic_ryzen_9800x3d() -> Vec<CpuSetEntry> {
        (0..16u8)
            .map(|lp| CpuSetEntry {
                id: 256 + u32::from(lp),
                group: 0,
                logical_processor: lp,
                core_index: lp / 2,
                last_level_cache: 0,
                efficiency_class: 0,
            })
            .collect()
    }

    #[test]
    fn critical_ideals_use_real_smt_pairs_within_the_process_mask() {
        let mut entries = synthetic_ryzen_9800x3d();
        for e in &mut entries {
            e.core_index = e.logical_processor % 8;
        }
        entries.reverse();
        assert_eq!(critical_ideals(&entries, 0xfcfc), Some([2, 3]));
        assert_eq!(critical_ideals(&entries, 0xffff), None);
        assert_eq!(critical_ideals(&entries, 0x0fff), None);
        entries[0].last_level_cache = 1;
        assert_eq!(critical_ideals(&entries, 0xfcfc), None);
        entries[0].last_level_cache = 0;
        entries[0].efficiency_class = 1;
        assert_eq!(critical_ideals(&entries, 0xfcfc), None);
    }

    #[test]
    fn mode_resolution_composes_xiaohu_and_victory_aliases() {
        // Default is Fast.
        assert_eq!(resolve_mode(None, None, false, false), Mode::Fast);
        assert_eq!(resolve_mode(None, None, false, true), Mode::Fast);
        // VICTORY_HYBRID_PCORE=1 activates Hybrid on hybrid CPUs only.
        assert_eq!(resolve_mode(None, None, true, true), Mode::Hybrid);
        assert_eq!(resolve_mode(None, None, true, false), Mode::Fast);
        // VICTORY_HYBRID_PCORE=1 still wins on hybrid CPUs when VICTORY_TITLE_UNPACK_AFFINITY=0.
        assert_eq!(resolve_mode(None, Some("0"), true, true), Mode::Hybrid);
        // Explicit VICTORY_TITLE_UNPACK_AFFINITY modes.
        assert_eq!(resolve_mode(None, Some("1"), false, false), Mode::Fast);
        assert_eq!(resolve_mode(None, Some("title"), false, false), Mode::Title);
        assert_eq!(resolve_mode(None, Some("free"), false, false), Mode::Free);
        assert_eq!(resolve_mode(None, Some("0"), false, false), Mode::Free);
        // Explicit XIAOHU_CORES / VICTORY_CORES overrides everything.
        assert_eq!(resolve_mode(Some("free"), Some("1"), true, true), Mode::Free);
        assert_eq!(resolve_mode(Some("title"), None, true, true), Mode::Title);
        assert_eq!(resolve_mode(Some("hybrid"), None, false, true), Mode::Hybrid);
        assert_eq!(resolve_mode(Some("hybrid"), None, false, false), Mode::Fast);
        assert_eq!(parse_title_affinity_mode(None), TitleAffinityMode::Remap);
        assert_eq!(parse_title_affinity_mode(Some("free")), TitleAffinityMode::Free);
        assert_eq!(parse_title_affinity_mode(Some("KEEP")), TitleAffinityMode::Keep);
    }

    #[test]
    fn the_sound_decoder_is_only_kept_off_low_power_cores() {
        let topo = classify_topology(&synthetic_ultra_9_185h_3tier());
        for mode in [Mode::Fast, Mode::Hybrid, Mode::Title] {
            let sets = sound_worker_sets(&topo, mode).expect("this processor has low-power cores");
            assert_eq!(sets.len(), 20);
            assert!(topo.lpe_core_sets.iter().all(|set| !sets.contains(set)));
        }
        assert_eq!(sound_worker_sets(&topo, Mode::Free), None);
        for (p, e) in [(8, 0), (8, 16)] {
            let topo = classify_topology(&made_up(p, false, e, 0));
            assert_eq!(sound_worker_sets(&topo, Mode::Fast), None, "{p}+{e}");
        }
    }

    #[test]
    fn ultra_9_185h_3tier_and_2class_llc_split_exclude_lpe() {
        let topo = classify_topology(&synthetic_ultra_9_185h_3tier());
        assert!(topo.is_hybrid);
        assert_eq!(topo.p_core_physical_count, 6);
        assert_eq!(topo.e_core_physical_count, 8);
        assert_eq!(topo.lpe_core_physical_count, 2);
        assert_eq!(topo.p_core_primary_lps, vec![0, 2, 4, 6, 8, 10]);
        assert_eq!(topo.e_core_sets, (268..276).collect::<Vec<_>>());
        assert_eq!(topo.lpe_core_sets, vec![276, 277]);
        assert_eq!(topo.compute_tile_sets.len(), 20);

        let all_e: usize = (12..20).fold(0, |m, lp| m | (1 << lp));
        let all_p_primary: usize = [0, 2, 4, 6, 8, 10].iter().fold(0, |m, &lp| m | (1 << lp));
        let lpe_mask: usize = (1 << 20) | (1 << 21);
        assert_eq!(remap_title_affinity_mask_for(&topo, 0x1F00), all_e);
        assert_eq!(remap_title_affinity_mask_for(&topo, 0x3F00), all_e);
        assert_eq!(remap_title_affinity_mask_for(&topo, 0x00FF), all_p_primary | all_e);
        assert_eq!(remap_title_affinity_mask_for(&topo, 0x00FF) & lpe_mask, 0);
        assert_eq!(remap_title_affinity_mask_for(&topo, 1 << 0), 1 << 0);
        assert_eq!(remap_title_affinity_mask_for(&topo, 1 << 1), 1 << 2);
        assert_eq!(remap_title_affinity_mask_for(&topo, 1 << 13).count_ones(), 1);
        assert_eq!(remap_title_affinity_mask_for(&topo, 1 << 13) & lpe_mask, 0);

        // 2-class Windows reporting with disjoint LLC for SoC LP-E.
        let mut two_class = synthetic_ultra_9_185h_3tier();
        for e in &mut two_class {
            e.efficiency_class = if e.efficiency_class == 2 { 1 } else { 0 };
        }
        let topo2 = classify_topology(&two_class);
        assert!(topo2.is_hybrid);
        assert_eq!(topo2.e_core_physical_count, 8);
        assert_eq!(topo2.lpe_core_physical_count, 2);
        assert_eq!(topo2.lpe_core_sets, vec![276, 277]);
    }

    #[test]
    fn i9_14900k_and_ultra_7_265k_remap_cleanly() {
        let t14 = classify_topology(&synthetic_i9_14900k());
        assert!(t14.is_hybrid);
        assert_eq!(t14.p_core_physical_count, 8);
        assert_eq!(t14.e_core_physical_count, 16);
        let p_primary: usize = (0..8).fold(0, |m, c| m | (1 << (c * 2)));
        let all_e: usize = (16..32).fold(0, |m, lp| m | (1 << lp));
        assert_eq!(remap_title_affinity_mask_for(&t14, 0x00FF), p_primary);
        assert_eq!(remap_title_affinity_mask_for(&t14, 0x1F00), all_e);

        let t265 = classify_topology(&synthetic_ultra_7_265k());
        assert!(t265.is_hybrid);
        assert_eq!(t265.p_core_primary_lps, vec![0, 1, 6, 7, 8, 9, 18, 19]);
        let expected_p: usize = [0, 1, 6, 7, 8, 9, 18, 19].iter().fold(0, |m, &p| m | (1 << p));
        let expected_e: usize = [2, 3, 4, 5, 10, 11, 12, 13, 14, 15, 16, 17]
            .iter()
            .fold(0, |m, &p| m | (1 << p));
        assert_eq!(remap_title_affinity_mask_for(&t265, 0x00FF), expected_p);
        assert_eq!(remap_title_affinity_mask_for(&t265, 0x3F00), expected_e);
    }

    #[test]
    fn hybrid_workers_default_and_explicit_pool_policy() {
        assert_eq!(super::worker_pool_policy(None, false), HybridPoolsPolicy::Legacy);
        assert_eq!(super::worker_pool_policy(None, true), HybridPoolsPolicy::Soft);
        for value in ["off", "legacy", "pcore-first", "soft"] {
            assert_eq!(super::worker_pool_policy(Some(value), true), parse_hybrid_pools_policy(Some(value)));
        }
    }

    #[test]
    fn hybrid_pools_policy_parser_and_pool_classifier() {
        // Default is Legacy (switch off).
        assert_eq!(parse_hybrid_pools_policy(None), HybridPoolsPolicy::Legacy);
        assert_eq!(parse_hybrid_pools_policy(Some("")), HybridPoolsPolicy::Legacy);
        assert_eq!(parse_hybrid_pools_policy(Some("legacy")), HybridPoolsPolicy::Legacy);
        assert_eq!(parse_hybrid_pools_policy(Some("0")), HybridPoolsPolicy::Legacy);
        assert_eq!(parse_hybrid_pools_policy(Some("off")), HybridPoolsPolicy::Legacy);
        assert_eq!(parse_hybrid_pools_policy(Some("unknown")), HybridPoolsPolicy::Legacy);
        // pcore-first aliases.
        for v in ["pcore-first", "PCORE_FIRST", "pcore", "1", "on", "true"] {
            assert_eq!(
                parse_hybrid_pools_policy(Some(v)),
                HybridPoolsPolicy::PcoreFirst,
                "{v}"
            );
        }
        // soft aliases.
        for v in ["soft", "SOFT", "cpuset", "cpusets"] {
            assert_eq!(
                parse_hybrid_pools_policy(Some(v)),
                HybridPoolsPolicy::Soft,
                "{v}"
            );
        }

        assert_eq!(parse_hybrid_pools_policy(Some(" Wide ")), HybridPoolsPolicy::Wide);

        // Single-core pins.
        assert_eq!(classify_title_pool(1 << 0, Some(0), None), TitlePoolRole::SingleCorePin);
        assert_eq!(classify_title_pool(1 << 13, Some(15), None), TitlePoolRole::SingleCorePin);
        // Known frame-critical console masks (recording workers 0x1F00, job workers 0x00FF).
        assert_eq!(classify_title_pool(0x1F00, Some(0), None), TitlePoolRole::FrameCritical);
        assert_eq!(classify_title_pool(0x1F00, Some(-1), None), TitlePoolRole::FrameCritical);
        assert_eq!(classify_title_pool(0x00FF, Some(2), None), TitlePoolRole::FrameCritical);
        assert_eq!(classify_title_pool(0x00FF, Some(-1), None), TitlePoolRole::FrameCritical);
        // 0x3F00 audio TIME_CRITICAL / ABOVE_NORMAL stays frame-critical.
        assert_eq!(classify_title_pool(0x3F00, Some(15), None), TitlePoolRole::FrameCritical);
        assert_eq!(classify_title_pool(0x3F00, Some(1), None), TitlePoolRole::FrameCritical);
        assert_eq!(classify_title_pool(0x3F00, None, None), TitlePoolRole::FrameCritical);
        // Low-priority wide pools (streaming, Bink/movie decode, async I/O) are background.
        assert_eq!(classify_title_pool(0x3FFF, Some(-1), None), TitlePoolRole::Background);
        assert_eq!(classify_title_pool(0x3FFF, Some(-2), None), TitlePoolRole::Background);
        assert_eq!(classify_title_pool(0x00FF_FFFF, Some(-1), None), TitlePoolRole::Background);
        // Thread description overrides when present.
        assert_eq!(
            classify_title_pool(0x3FFF, Some(0), Some("StreamingWorker")),
            TitlePoolRole::Background
        );
        assert_eq!(
            classify_title_pool(0x3FFF, Some(0), Some("BinkDecompress")),
            TitlePoolRole::Background
        );
        assert_eq!(
            classify_title_pool(0x3FFF, Some(-1), Some("Subrender:00")),
            TitlePoolRole::FrameCritical
        );
        // THREAD_PRIORITY_ERROR_RETURN (i32::MAX) is ignored, defaulting to frame-critical.
        assert_eq!(
            classify_title_pool(0x3FFF, Some(i32::MAX), None),
            TitlePoolRole::FrameCritical
        );
    }

    #[test]
    fn hybrid_pools_pcore_first_and_soft_on_i7_13700k_8p_8e() {
        let t = classify_topology(&synthetic_i7_13700k());
        assert!(t.is_hybrid);
        assert_eq!(t.p_core_physical_count, 8);
        assert_eq!(t.p_core_lps.len(), 16);
        assert_eq!(t.e_core_physical_count, 8);

        let all_p: usize = 0x0000_FFFF;
        let p_primary: usize = 0x5555;
        let all_e: usize = 0x00FF_0000;
        let all_compute: usize = all_p | all_e;

        // Legacy reproduces v3.1.6 exactly (0x1F00/0x3F00 exiled to E-cores).
        assert_eq!(
            plan_hybrid_affinity(&t, 0x00FF, HybridPoolsPolicy::Legacy, TitlePoolRole::FrameCritical),
            HybridAffinityPlan { hard_mask: Some(p_primary), soft_target: SoftCpuSetTarget::None }
        );
        assert_eq!(
            plan_hybrid_affinity(&t, 0x1F00, HybridPoolsPolicy::Legacy, TitlePoolRole::FrameCritical),
            HybridAffinityPlan { hard_mask: Some(all_e), soft_target: SoftCpuSetTarget::None }
        );
        assert_eq!(
            plan_hybrid_affinity(&t, 0x3F00, HybridPoolsPolicy::Legacy, TitlePoolRole::FrameCritical),
            HybridAffinityPlan { hard_mask: Some(all_e), soft_target: SoftCpuSetTarget::None }
        );

        // PcoreFirst: 0x1F00 (5 recording), 0x00FF (8 jobs), 0x3F00 (6 audio), 0x3FFF (14) all fit in 16 P-LPs.
        for mask in [0x00FFusize, 0x1F00, 0x3F00, 0x3FFF] {
            let plan = plan_hybrid_affinity(
                &t,
                mask,
                HybridPoolsPolicy::PcoreFirst,
                TitlePoolRole::FrameCritical,
            );
            assert_eq!(plan.hard_mask, Some(all_p), "mask {mask:#x} must stay on all 16 P-LPs");
            assert_eq!(plan.soft_target, SoftCpuSetTarget::PCores);
        }
        // Pool wider than 16 P-LPs (all 24 host LPs) spills onto compute-tile E-cores with P preferred.
        assert_eq!(
            plan_hybrid_affinity(
                &t,
                0x00FF_FFFF,
                HybridPoolsPolicy::PcoreFirst,
                TitlePoolRole::FrameCritical,
            ),
            HybridAffinityPlan { hard_mask: Some(all_compute), soft_target: SoftCpuSetTarget::PCores }
        );
        // Background pool prefers the 8 E-cores softly while staying on compute tile.
        assert_eq!(
            plan_hybrid_affinity(
                &t,
                0x3FFF,
                HybridPoolsPolicy::PcoreFirst,
                TitlePoolRole::Background,
            ),
            HybridAffinityPlan { hard_mask: Some(all_compute), soft_target: SoftCpuSetTarget::ECores }
        );
        // Single-core pins stay bit-for-bit identical to Legacy.
        for bit in [0usize, 1, 7, 8, 13] {
            let pin = 1usize << bit;
            let legacy = plan_hybrid_affinity(&t, pin, HybridPoolsPolicy::Legacy, TitlePoolRole::SingleCorePin);
            let pcore = plan_hybrid_affinity(&t, pin, HybridPoolsPolicy::PcoreFirst, TitlePoolRole::SingleCorePin);
            assert_eq!(pcore, legacy, "single-core pin 1<<{bit} must stay unchanged");
        }

        // Soft alternative: drops restrictive hard masks over P+E, prefers P for frame-critical & pins, E for background.
        assert_eq!(
            plan_hybrid_affinity(&t, 0x1F00, HybridPoolsPolicy::Soft, TitlePoolRole::FrameCritical),
            HybridAffinityPlan { hard_mask: None, soft_target: SoftCpuSetTarget::PCores }
        );
        assert_eq!(
            plan_hybrid_affinity(&t, 1 << 1, HybridPoolsPolicy::Soft, TitlePoolRole::SingleCorePin),
            HybridAffinityPlan { hard_mask: None, soft_target: SoftCpuSetTarget::PCores }
        );
        assert_eq!(
            plan_hybrid_affinity(&t, 0x3FFF, HybridPoolsPolicy::Soft, TitlePoolRole::Background),
            HybridAffinityPlan { hard_mask: None, soft_target: SoftCpuSetTarget::ECores }
        );

        // Frame-thread and CreateThread soft targets: Legacy keeps primary P / compute-tile; new policies use all P-LPs.
        assert_eq!(hybrid_frame_thread_sets(&t, HybridPoolsPolicy::Legacy), t.p_core_primary_sets.as_slice());
        assert_eq!(hybrid_frame_thread_sets(&t, HybridPoolsPolicy::PcoreFirst), t.p_core_sets.as_slice());
        assert_eq!(hybrid_frame_thread_sets(&t, HybridPoolsPolicy::Soft), t.p_core_sets.as_slice());
        assert_eq!(hybrid_create_thread_sets(&t, HybridPoolsPolicy::Legacy), t.compute_tile_sets.as_slice());
        assert_eq!(hybrid_create_thread_sets(&t, HybridPoolsPolicy::PcoreFirst), t.p_core_sets.as_slice());
        assert_eq!(hybrid_create_thread_sets(&t, HybridPoolsPolicy::Soft), t.p_core_sets.as_slice());
    }

    #[test]
    fn hybrid_pools_pcore_first_and_soft_on_i5_12600k_6p_4e() {
        let t = classify_topology(&synthetic_i5_12600k());
        assert!(t.is_hybrid);
        assert_eq!(t.p_core_physical_count, 6);
        assert_eq!(t.p_core_lps.len(), 12);
        assert_eq!(t.e_core_physical_count, 4);

        let all_p: usize = 0x0000_0FFF;
        let all_e: usize = 0x0000_F000;
        let all_compute: usize = 0x0000_FFFF;

        // The plain remap puts 5 recording threads (0x1F00) on 4 E-cores. With room asked for the pool
        // also gets the P-cores' second halves, or everything; the job pool (6 + 4 processors for 8)
        // keeps its mask.
        assert_eq!(remap_title_affinity_mask_for(&t, 0x1F00), all_e);
        for mask in [0x1F00usize, 0x3F00] {
            let mapped = remap_title_affinity_mask_for(&t, mask);
            assert_eq!(widen_short_pool(&t, mask, mapped, PoolRoom::Off), all_e, "{mask:#x}");
            assert_eq!(widen_short_pool(&t, mask, mapped, PoolRoom::Halves), 0xFAAA, "{mask:#x}");
            assert_eq!(widen_short_pool(&t, mask, mapped, PoolRoom::All), all_compute, "{mask:#x}");
        }
        let jobs = remap_title_affinity_mask_for(&t, 0x00FF);
        assert_eq!(widen_short_pool(&t, 0x00FF, jobs, PoolRoom::All), jobs);

        // PcoreFirst: 0x00FF (8), 0x1F00 (5), 0x3F00 (6) all fit in 12 P-LPs (0 E-cores).
        for mask in [0x00FFusize, 0x1F00, 0x3F00] {
            assert_eq!(
                plan_hybrid_affinity(&t, mask, HybridPoolsPolicy::PcoreFirst, TitlePoolRole::FrameCritical),
                HybridAffinityPlan { hard_mask: Some(all_p), soft_target: SoftCpuSetTarget::PCores }
            );
        }
        // 0x3FFF (14 > 12 P-LPs) spills cleanly onto compute-tile E-cores with P preferred.
        assert_eq!(
            plan_hybrid_affinity(&t, 0x3FFF, HybridPoolsPolicy::PcoreFirst, TitlePoolRole::FrameCritical),
            HybridAffinityPlan { hard_mask: Some(all_compute), soft_target: SoftCpuSetTarget::PCores }
        );
        // Background pool prefers the 4 E-cores (4 >= MIN_OFFLOAD_E_CORES).
        assert_eq!(
            plan_hybrid_affinity(&t, 0x3FFF, HybridPoolsPolicy::PcoreFirst, TitlePoolRole::Background),
            HybridAffinityPlan { hard_mask: Some(all_compute), soft_target: SoftCpuSetTarget::ECores }
        );
        // Single-core pins unchanged from Legacy (1<<0 -> LP 0, 1<<1 -> LP 2, 1<<13 -> LP 13).
        assert_eq!(
            plan_hybrid_affinity(&t, 1 << 0, HybridPoolsPolicy::PcoreFirst, TitlePoolRole::SingleCorePin).hard_mask,
            Some(1 << 0)
        );
        assert_eq!(
            plan_hybrid_affinity(&t, 1 << 1, HybridPoolsPolicy::PcoreFirst, TitlePoolRole::SingleCorePin).hard_mask,
            Some(1 << 2)
        );
        assert_eq!(
            plan_hybrid_affinity(&t, 1 << 13, HybridPoolsPolicy::PcoreFirst, TitlePoolRole::SingleCorePin).hard_mask,
            Some(1 << 13)
        );
        // Soft drops hard mask across P+E and prefers P-cores.
        assert_eq!(
            plan_hybrid_affinity(&t, 0x1F00, HybridPoolsPolicy::Soft, TitlePoolRole::FrameCritical),
            HybridAffinityPlan { hard_mask: None, soft_target: SoftCpuSetTarget::PCores }
        );
    }

    #[test]
    fn hybrid_pools_pcore_first_and_soft_on_i9_14900k_8p_16e_and_ultra_7_265k_8p_12e() {
        // i9-14900K (8P/16T + 16E = 32 LPs).
        let t14 = classify_topology(&synthetic_i9_14900k());
        let p14: usize = 0x0000_FFFF;
        let all14: usize = 0xFFFF_FFFF;
        assert_eq!(
            plan_hybrid_affinity(&t14, 0x1F00, HybridPoolsPolicy::PcoreFirst, TitlePoolRole::FrameCritical),
            HybridAffinityPlan { hard_mask: Some(p14), soft_target: SoftCpuSetTarget::PCores }
        );
        assert_eq!(
            plan_hybrid_affinity(&t14, 0x00FF, HybridPoolsPolicy::PcoreFirst, TitlePoolRole::FrameCritical),
            HybridAffinityPlan { hard_mask: Some(p14), soft_target: SoftCpuSetTarget::PCores }
        );
        assert_eq!(
            plan_hybrid_affinity(&t14, 0x3FFF, HybridPoolsPolicy::PcoreFirst, TitlePoolRole::FrameCritical),
            HybridAffinityPlan { hard_mask: Some(p14), soft_target: SoftCpuSetTarget::PCores }
        );
        assert_eq!(
            plan_hybrid_affinity(&t14, all14, HybridPoolsPolicy::PcoreFirst, TitlePoolRole::FrameCritical),
            HybridAffinityPlan { hard_mask: Some(all14), soft_target: SoftCpuSetTarget::PCores }
        );
        assert_eq!(
            plan_hybrid_affinity(&t14, 0x3FFF, HybridPoolsPolicy::PcoreFirst, TitlePoolRole::Background),
            HybridAffinityPlan { hard_mask: Some(all14), soft_target: SoftCpuSetTarget::ECores }
        );
        assert_eq!(
            plan_hybrid_affinity(&t14, 0x1F00, HybridPoolsPolicy::Soft, TitlePoolRole::FrameCritical),
            HybridAffinityPlan { hard_mask: None, soft_target: SoftCpuSetTarget::PCores }
        );

        // Core Ultra 7 265K (8P/8T no-SMT + 12E = 20 LPs; P-cores are non-contiguous).
        let t265 = classify_topology(&synthetic_ultra_7_265k());
        let expected_p: usize = [0, 1, 6, 7, 8, 9, 18, 19].iter().fold(0, |m, &p| m | (1 << p));
        let expected_e: usize = [2, 3, 4, 5, 10, 11, 12, 13, 14, 15, 16, 17]
            .iter()
            .fold(0, |m, &p| m | (1 << p));
        let all265 = expected_p | expected_e;
        // 0x00FF (8), 0x1F00 (5), 0x3F00 (6) all get the 8 P-cores first instead of E-only.
        for mask in [0x00FFusize, 0x1F00, 0x3F00] {
            assert_eq!(
                plan_hybrid_affinity(&t265, mask, HybridPoolsPolicy::PcoreFirst, TitlePoolRole::FrameCritical),
                HybridAffinityPlan { hard_mask: Some(expected_p), soft_target: SoftCpuSetTarget::PCores }
            );
        }
        // 0x3FFF (14 > 8 P-LPs) spills onto the 12 E-cores with P preferred.
        assert_eq!(
            plan_hybrid_affinity(&t265, 0x3FFF, HybridPoolsPolicy::PcoreFirst, TitlePoolRole::FrameCritical),
            HybridAffinityPlan { hard_mask: Some(all265), soft_target: SoftCpuSetTarget::PCores }
        );
        // Background pool prefers the 12 E-cores.
        assert_eq!(
            plan_hybrid_affinity(&t265, 0x3FFF, HybridPoolsPolicy::PcoreFirst, TitlePoolRole::Background),
            HybridAffinityPlan { hard_mask: Some(all265), soft_target: SoftCpuSetTarget::ECores }
        );
        // Single-core pins unchanged on 265K (1<<2 -> LP 6, 1<<13 -> LP 11).
        assert_eq!(
            plan_hybrid_affinity(&t265, 1 << 2, HybridPoolsPolicy::PcoreFirst, TitlePoolRole::SingleCorePin).hard_mask,
            Some(1 << 6)
        );
        assert_eq!(
            plan_hybrid_affinity(&t265, 1 << 13, HybridPoolsPolicy::PcoreFirst, TitlePoolRole::SingleCorePin).hard_mask,
            Some(1 << 11)
        );
        // Soft mode on 265K lets Windows run across all 20 P+E cores with P preferred.
        assert_eq!(
            plan_hybrid_affinity(&t265, 0x1F00, HybridPoolsPolicy::Soft, TitlePoolRole::FrameCritical),
            HybridAffinityPlan { hard_mask: None, soft_target: SoftCpuSetTarget::PCores }
        );

        // 3-tier Core Ultra 9 185H (6P/12T + 8E + 2LP-E): LP-E (bits 20..21) strictly excluded under ALL policies.
        let t185 = classify_topology(&synthetic_ultra_9_185h_3tier());
        let lpe_mask: usize = (1 << 20) | (1 << 21);
        let compute_185: usize = 0x000F_FFFF;
        let p_185: usize = 0x0000_0FFF;
        assert_eq!(
            plan_hybrid_affinity(&t185, 0x1F00, HybridPoolsPolicy::PcoreFirst, TitlePoolRole::FrameCritical),
            HybridAffinityPlan { hard_mask: Some(p_185), soft_target: SoftCpuSetTarget::PCores }
        );
        let spill_185 = plan_hybrid_affinity(&t185, 0x3FFF, HybridPoolsPolicy::PcoreFirst, TitlePoolRole::FrameCritical);
        assert_eq!(spill_185.hard_mask, Some(compute_185));
        assert_eq!(spill_185.hard_mask.unwrap() & lpe_mask, 0);
        let soft_185 = plan_hybrid_affinity(&t185, 0x1F00, HybridPoolsPolicy::Soft, TitlePoolRole::FrameCritical);
        assert_eq!(soft_185.hard_mask, Some(compute_185));
        assert_eq!(soft_185.hard_mask.unwrap() & lpe_mask, 0);
        assert_eq!(soft_185.soft_target, SoftCpuSetTarget::PCores);

        // Non-hybrid Ryzen 9800X3D: no-op under all policies.
        let t9800 = classify_topology(&synthetic_ryzen_9800x3d());
        for policy in [HybridPoolsPolicy::Legacy, HybridPoolsPolicy::PcoreFirst, HybridPoolsPolicy::Soft] {
            assert_eq!(
                plan_hybrid_affinity(&t9800, 0x1F00, policy, TitlePoolRole::FrameCritical),
                HybridAffinityPlan { hard_mask: Some(0x1F00), soft_target: SoftCpuSetTarget::None }
            );
        }
    }

    /// `p` P-cores (two processors each with `halves`), then `e` E-cores, then
    /// `lpe` low-power E-cores on a cache of their own, all in one group.
    fn made_up(p: u8, halves: bool, e: u8, lpe: u8) -> Vec<CpuSetEntry> {
        let mut out = Vec::new();
        let mut add = |core: u8, class: u8, cache: u8| {
            let lp = out.len() as u8;
            out.push(CpuSetEntry {
                id: 256 + u32::from(lp),
                group: 0,
                logical_processor: lp,
                core_index: core,
                last_level_cache: cache,
                efficiency_class: class,
            });
        };
        for core in 0..p {
            for _ in 0..if halves { 2 } else { 1 } {
                add(core, 2, 0);
            }
        }
        for core in 0..e {
            add(p + core, 1, 0);
        }
        for core in 0..lpe {
            add(p + e + core, 0, 1);
        }
        out
    }

    const CONSOLE_POOLS: [usize; 4] = [0x00FF, 0x1F00, 0x3F00, 0x3FFF];

    fn widened(topo: &CpuTopology, mask: usize) -> usize {
        widen_short_pool(topo, mask, remap_title_affinity_mask_for(topo, mask), PoolRoom::All)
    }

    #[test]
    fn a_uniform_processor_can_stand_in_for_one_with_fast_and_slow_cores() {
        assert_eq!(parse_simulated_cores(" 6 + 4 "), Some((6, 4)));
        for bad in ["6", "6+", "+4", "0+4", "6+0", "6+4+2", "six+4"] {
            assert_eq!(parse_simulated_cores(bad), None, "{bad:?}");
        }
        // Eight cores with halves as 6+4: twelve fast processors, four slow ones, as on a real 6+4.
        let host = made_up(8, true, 0, 0);
        let made = simulate_core_kinds(&host, 6, 4).expect("16 processors hold 6+4");
        let topo = classify_topology(&made);
        assert_eq!((topo.p_core_physical_count, topo.e_core_physical_count), (6, 4));
        assert_eq!(remap_title_affinity_mask_for(&topo, 0x1F00), 0xF000);
        assert_eq!(fast_mask(&cores_of(&made)), Some(0x0FFF));
        // 4+4 leaves the last four processors out; 8+4 does not fit, nor does a processor with two kinds.
        assert_eq!(simulate_core_kinds(&host, 4, 4).map(|made| made.len()), Some(12));
        assert_eq!(simulate_core_kinds(&host, 8, 4), None);
        assert_eq!(simulate_core_kinds(&host, 9, 1), None);
        assert_eq!(simulate_core_kinds(&made_up(6, true, 4, 0), 4, 4), None);
        assert_eq!(simulate_core_kinds(&[], 1, 1), None);
    }

    #[test]
    fn pool_room_is_off_unless_asked_for() {
        let room = |v: &str| parse_pool_room(Some(std::ffi::OsStr::new(v)));
        assert_eq!(parse_pool_room(None), PoolRoom::Off);
        for (v, want) in [
            ("", PoolRoom::Off),
            ("0", PoolRoom::Off),
            ("off", PoolRoom::Off),
            ("wide", PoolRoom::Off),
            ("1", PoolRoom::Halves),
            (" Halves ", PoolRoom::Halves),
            ("ALL", PoolRoom::All),
        ] {
            assert_eq!(room(v), want, "{v:?}");
        }
    }

    #[test]
    fn the_pin_on_a_slow_core_gets_all_of_them_and_the_others_stay() {
        let of = |p, two, e, lpe| classify_topology(&made_up(p, two, e, lpe));
        let widened = |topo: &CpuTopology, mask| {
            widen_slow_pin(topo, mask, remap_title_affinity_mask_for(topo, mask))
        };
        // 6+4, 6+8, 8+12 and 8+16 without halves, 4+8+2 with halves; in the last
        // but one row the pin was on a low-power core.
        for (topo, slow) in [
            (of(6, true, 4, 0), 0xF000_usize),
            (of(6, true, 8, 0), 0xF_F000),
            (of(8, false, 12, 0), 0xF_FF00),
            (of(8, false, 16, 0), 0xFF_FF00),
            (of(2, true, 8, 2), 0xFF0),
            (of(4, true, 8, 2), 0xFF00),
        ] {
            assert_eq!(remap_title_affinity_mask_for(&topo, 1 << 13).count_ones(), 1);
            assert_eq!(widened(&topo, 1 << 13), slow);
            for mask in [1, 1 << 1] {
                assert_eq!(widened(&topo, mask), remap_title_affinity_mask_for(&topo, mask), "{mask:#x}");
            }
        }
        // A P-core's second half (8+8), a processor the host has not (4+4 has
        // twelve), one kind of core.
        for topo in [of(8, true, 8, 0), of(4, true, 4, 0), of(8, true, 0, 0)] {
            assert_eq!(widened(&topo, 1 << 13), remap_title_affinity_mask_for(&topo, 1 << 13));
        }
        assert_eq!(widened(&of(4, true, 4, 0), 1 << 13), 1 << 13);
    }

    #[test]
    fn second_halves_go_only_to_pools_on_too_few_slow_cores() {
        let halves = |topo: &CpuTopology, mask| {
            widen_short_pool(topo, mask, remap_title_affinity_mask_for(topo, mask), PoolRoom::Halves)
        };
        let of = |p, two, e, lpe| classify_topology(&made_up(p, two, e, lpe));
        for (topo, room) in [
            (of(8, true, 4, 0), 0xF_AAAA_usize),
            (of(6, true, 4, 0), 0xFAAA),
            (of(4, true, 4, 0), 0xFAA),
            (of(6, true, 4, 2), 0xFAAA),
        ] {
            assert_eq!(halves(&topo, 0x1F00), room);
            assert_eq!(halves(&topo, 0x3F00), room);
            // No first half of a P-core: main, render and the pacer are there.
            assert_eq!(room & lp_mask(&topo.p_core_primary_lps), 0);
            for mask in [0x00FFusize, 0x3FFF, 1, 1 << 1, 1 << 13] {
                assert_eq!(halves(&topo, mask), remap_title_affinity_mask_for(&topo, mask), "{mask:#x}");
            }
        }
        // P-cores without halves (6+4, 4+4), enough E-cores, one kind of core: unchanged.
        for topo in [
            of(6, false, 4, 0),
            of(4, false, 4, 0),
            of(2, true, 4, 0),
            of(8, true, 8, 0),
            of(8, true, 16, 0),
            of(8, false, 12, 0),
            of(4, true, 8, 2),
            of(8, true, 0, 0),
        ] {
            for mask in CONSOLE_POOLS {
                assert_eq!(halves(&topo, mask), remap_title_affinity_mask_for(&topo, mask), "{mask:#x}");
            }
        }
    }

    #[test]
    fn with_all_room_a_pool_never_gets_fewer_processors_than_the_console_gave_it() {
        // 8+16 and 6+8 with halves, 8+16 and 8+12 without: every pool had its width already.
        for (p, halves, e) in [(8, true, 16), (6, true, 8), (8, false, 16), (8, false, 12)] {
            let topo = classify_topology(&made_up(p, halves, e, 0));
            for mask in CONSOLE_POOLS {
                assert_eq!(widened(&topo, mask), remap_title_affinity_mask_for(&topo, mask), "{p}+{e} {mask:#x}");
            }
        }
        // 4+8+2: the pool of all fourteen had twelve; the low-power cores stay out.
        let small = classify_topology(&made_up(4, true, 8, 2));
        assert_eq!(small.lpe_core_physical_count, 2);
        assert_eq!(remap_title_affinity_mask_for(&small, 0x3FFF).count_ones(), 12);
        assert_eq!(widened(&small, 0x3FFF), 0xFFFF);
        assert_eq!(widened(&small, 0x1F00), 0xFF00);
        // Four E-cores: the recording and sound pools had four processors for five and six.
        let eight_four = classify_topology(&made_up(8, true, 4, 0));
        assert_eq!(remap_title_affinity_mask_for(&eight_four, 0x1F00), 0xF_0000);
        assert_eq!(widened(&eight_four, 0x1F00), 0xF_FFFF);
        assert_eq!(widened(&eight_four, 0x3F00), 0xF_FFFF);
        assert_eq!(widened(&eight_four, 0x00FF), 0x5555);
        let four_four = classify_topology(&made_up(4, true, 4, 0));
        assert_eq!(widened(&four_four, 0x1F00), 0xFFF);
        assert_eq!(widened(&four_four, 0x00FF).count_ones(), 8);
        for topo in [&small, &eight_four, &four_four] {
            for mask in CONSOLE_POOLS {
                let host = (topo.p_core_lps.len() + topo.e_core_lps.len()) as u32;
                assert!(widened(topo, mask).count_ones() >= mask.count_ones().min(host), "{mask:#x}");
            }
            // Pins and masks past the console's processors are left alone.
            for mask in (0..CONSOLE_PROCESSORS).map(|bit| 1usize << bit).chain([0xF_FFFF]) {
                assert_eq!(widened(topo, mask), remap_title_affinity_mask_for(topo, mask), "{mask:#x}");
            }
        }
    }

    #[test]
    fn the_titles_any_processor_is_every_fast_and_slow_core_and_no_console_pool() {
        for (host, mask) in [(12, 0xFFF_usize), (16, 0xFFFF), (20, 0xF_FFFF), (24, 0xFF_FFFF), (28, 0xFFF_FFFF), (32, 0)] {
            assert_eq!(title_mask_of_all(host), mask, "{host}");
        }
        // 12450H, 12600K, 12700K, 13700K, 14700K: every processor, where the console remap left the second halves out.
        for (p, e, was) in [(4, 4, 8), (6, 4, 10), (8, 4, 12), (8, 8, 16), (8, 12, 20)] {
            let topo = classify_topology(&made_up(p, true, e, 0));
            let mask = title_mask_of_all(topo.logical_count);
            assert_eq!(any_processor_mask(&topo, mask), Some(mask), "{p}+{e}");
            assert_eq!(remap_title_affinity_mask_for(&topo, mask).count_ones(), was, "{p}+{e}");
        }
        // Low-power cores stay out.
        let laptop = classify_topology(&made_up(6, true, 8, 2));
        assert_eq!(any_processor_mask(&laptop, title_mask_of_all(laptop.logical_count)), Some(0xF_FFFF));
        // The console's pools and pins, 0 and a mask with a gap are no "any"; nor is anything with one kind of core.
        for topo in [&laptop, &classify_topology(&made_up(8, true, 16, 0)), &classify_topology(&made_up(2, true, 4, 0))] {
            for mask in CONSOLE_POOLS.into_iter().chain([0, 1, 1 << 1, 1 << 13, 1 << 15, 0x1F_FF00]) {
                assert_eq!(any_processor_mask(topo, mask), None, "{mask:#x}");
            }
        }
        assert_eq!(any_processor_mask(&classify_topology(&made_up(8, true, 0, 0)), 0xFFFF), None);
    }

    /// "Any processor" by the host's count: what the title asks, what it is
    /// mended to, and, from 32 processors on, what `title` placement made of
    /// it before (sixteen or more cores with two halves each).
    #[test]
    fn the_titles_any_processor_that_wrapped_is_every_processor_again() {
        let cores: Result<[u64; CONSOLE_PROCESSORS], NoCores> = Ok(std::array::from_fn(|k| 3 << (2 * k)));
        for (host, asked, mended, title_before) in [
            (12, 0xFFF_usize, None, None),
            (16, 0xFFFF, None, None),
            (20, 0xF_FFFF, None, None),
            (24, 0xFF_FFFF, None, None),
            (28, 0xFFF_FFFF, None, None),
            (32, 0, Some(0xFFFF_FFFF_usize), Some(Placed::AsItIs)),
            (36, 0xF, Some(0xF_FFFF_FFFF), Some(Placed::Host(0xFF))),
            (40, 0xFF, None, Some(Placed::Host(0xFFFF))),
            (48, 0xFFFF, Some(0xFFFF_FFFF_FFFF), Some(Placed::AsItIs)),
            (56, 0xFF_FFFF, Some(0xFF_FFFF_FFFF_FFFF), Some(Placed::AsItIs)),
            (64, 0, Some(usize::MAX), Some(Placed::AsItIs)),
        ] {
            assert_eq!(title_mask_of_all(host), asked, "{host}");
            assert_eq!(wrapped_any_mask(host, asked), mended, "{host}");
            if let Some(before) = title_before {
                assert_eq!(unpack_console_mask(&cores, asked as u64), before, "{host}");
            }
            // The console's pools and pins are never taken for it.
            for mask in CONSOLE_POOLS.into_iter().chain([1, 1 << 1, 1 << 13]) {
                assert_eq!(wrapped_any_mask(host, mask), None, "{host} {mask:#x}");
            }
        }
        // 33 and 46 would read as a single pin and the movie threads' mask; past one group nothing is known.
        for host in [0, 33, 46, 96, 128] {
            assert_eq!(wrapped_any_mask(host, title_mask_of_all(host)), None, "{host}");
        }
    }

    /// 8P+16E with halves, 32 processors: the empty mask got no plan at all,
    /// so a background thread kept the fast cores it was made for.
    #[test]
    fn the_wrapped_any_processor_gets_the_plan_of_its_pool_on_32_processors() {
        let topo = classify_topology(&synthetic_i9_14900k());
        let mended = wrapped_any_mask(topo.logical_count, title_mask_of_all(topo.logical_count)).unwrap();
        for policy in [HybridPoolsPolicy::PcoreFirst, HybridPoolsPolicy::Soft, HybridPoolsPolicy::Wide] {
            let hard_mask = (policy == HybridPoolsPolicy::PcoreFirst).then_some(0xFFFF_FFFF_usize);
            let usual = if policy == HybridPoolsPolicy::Wide {
                SoftCpuSetTarget::ComputeTile
            } else {
                SoftCpuSetTarget::PCores
            };
            for (priority, soft_target) in [(0, usual), (-1, SoftCpuSetTarget::ECores)] {
                let plan = |mask| plan_hybrid_affinity(&topo, mask, policy, classify_title_pool(mask, Some(priority), None));
                assert_eq!(plan(0), HybridAffinityPlan { hard_mask: Some(0), soft_target: SoftCpuSetTarget::None });
                assert_eq!(plan(mended), HybridAffinityPlan { hard_mask, soft_target }, "{policy:?} {priority}");
            }
        }
        // `legacy` keeps the empty mask: the whole one would lose the second halves (24 of 32).
        assert_eq!(remap_title_affinity_mask_for(&topo, 0), 0);
        assert_eq!(remap_title_affinity_mask_for(&topo, mended).count_ones(), 24);
        // Telling the title the console's 14 instead would do the same to every such thread.
        assert_eq!(remap_title_affinity_mask_for(&topo, title_mask_of_all(14)).count_ones(), 24);
    }

    #[test]
    fn wide_pools_use_both_kinds_of_core_and_never_the_low_power_ones() {
        for (p, halves, e, lpe) in [(8, false, 16, 0), (8, true, 16, 0), (6, true, 8, 0), (4, true, 8, 2)] {
            let topo = classify_topology(&made_up(p, halves, e, lpe));
            let compute = lp_mask(&topo.p_core_lps) | lp_mask(&topo.e_core_lps);
            let hard_mask = (lpe > 0).then_some(compute);
            let plan = |mask, role| plan_hybrid_affinity(&topo, mask, HybridPoolsPolicy::Wide, role);
            for mask in CONSOLE_POOLS {
                assert_eq!(
                    plan(mask, TitlePoolRole::FrameCritical),
                    HybridAffinityPlan { hard_mask, soft_target: SoftCpuSetTarget::ComputeTile }
                );
                assert_eq!(
                    plan(mask, TitlePoolRole::Background),
                    HybridAffinityPlan { hard_mask, soft_target: SoftCpuSetTarget::ECores }
                );
            }
            assert_eq!(
                plan(1, TitlePoolRole::SingleCorePin),
                HybridAffinityPlan { hard_mask, soft_target: SoftCpuSetTarget::PCores }
            );
            assert_eq!(hybrid_create_thread_sets(&topo, HybridPoolsPolicy::Wide), topo.compute_tile_sets.as_slice());
            assert_eq!(hybrid_frame_thread_sets(&topo, HybridPoolsPolicy::Wide), topo.p_core_sets.as_slice());
        }
    }

    #[test]
    fn frame_room_gives_the_layers_threads_the_second_halves_the_job_pool_leaves() {
        // Three with halves, and one without, where nothing changes.
        for (p, halves, e) in [(6, true, 4), (8, true, 8), (8, true, 16), (8, false, 12)] {
            let topo = classify_topology(&made_up(p, halves, e, 0));
            let jobs = remap_title_affinity_mask_for(&topo, CONSOLE_MASK_JOB_WORKERS) & lp_mask(&topo.p_core_lps);
            assert_eq!(jobs, lp_mask(&topo.p_core_primary_lps), "{p}+{e}");
            let legacy = HybridPoolsPolicy::Legacy;
            assert_eq!(frame_sets_with_room(&topo, legacy, false), topo.p_core_primary_sets.as_slice());
            let roomy = frame_sets_with_room(&topo, legacy, true);
            assert_eq!(roomy, topo.p_core_sets.as_slice());
            assert_eq!(roomy.len(), if halves { 2 * usize::from(p) } else { usize::from(p) });
            // The other policies give the frame threads that room already.
            assert_eq!(frame_sets_with_room(&topo, HybridPoolsPolicy::Soft, false), roomy);
        }
    }

    #[test]
    fn fast_cores_are_called_tight_only_below_what_the_game_keeps_busy_in_fast_mode() {
        let of = |p, halves, e, lpe| classify_topology(&made_up(p, halves, e, lpe));
        assert_eq!(tight_fast_cores(Mode::Fast, &of(8, false, 16, 0)), Some((8, 24)));
        assert_eq!(tight_fast_cores(Mode::Fast, &of(6, true, 8, 0)), None);
        assert_eq!(tight_fast_cores(Mode::Fast, &of(4, true, 8, 2)), Some((8, 16)));
        assert_eq!(tight_fast_cores(Mode::Fast, &of(8, true, 16, 0)), None);
        assert_eq!(tight_fast_cores(Mode::Hybrid, &of(8, false, 16, 0)), None);
        assert_eq!(tight_fast_cores(Mode::Fast, &of(8, false, 0, 0)), None);
    }

    /// Without frame generation, by processor: what every title thread was held
    /// to, and what its job and background threads may use with the switch.
    #[test]
    fn job_threads_may_use_the_slow_cores_only_where_the_fast_ones_are_few() {
        // Name; fast cores, with halves, slow, low-power; processors without the switch, and with it.
        type Row<'a> = (&'a str, (u8, bool, u8, u8), u32, u32);
        let rows: &[Row] = &[
            ("i3-1215U", (2, true, 4, 0), 4, 8),
            ("i5-1235U, i7-1255U, i5-1335U", (2, true, 8, 0), 4, 12),
            ("Core Ultra 5 125U, 7 155U", (2, true, 8, 2), 4, 12),
            ("Core Ultra 7 258V", (4, false, 4, 0), 4, 8),
            ("Core Ultra 5 225H", (4, false, 8, 2), 4, 12),
            ("i5-12450H, i5-13420H", (4, true, 4, 0), 8, 12),
            ("i5-1240P, i7-1260P, i5-1340P, i5-12500H", (4, true, 8, 0), 8, 16),
            ("Core Ultra 5 125H", (4, true, 8, 2), 8, 16),
            ("Core Ultra 5 225", (6, false, 4, 0), 6, 10),
            ("Core Ultra 5 245K", (6, false, 8, 0), 6, 14),
            ("Core Ultra 7 255H", (6, false, 8, 2), 6, 14),
            ("Core Ultra 7 265K", (8, false, 12, 0), 8, 20),
            ("Core Ultra 9 285K, 275HX", (8, false, 16, 0), 8, 24),
            ("i5-12600K, i5-13400, i7-12650H", (6, true, 4, 0), 12, 12),
            ("Core Ultra 7 155H", (6, true, 8, 2), 12, 12),
            ("i7-13700K", (8, true, 8, 0), 16, 16),
            ("i9-14900K", (8, true, 16, 0), 16, 16),
        ];
        for &(name, (p, halves, e, lpe), before, with_1) in rows {
            let topo = classify_topology(&made_up(p, halves, e, lpe));
            let fast = lp_mask(&topo.p_core_lps);
            let room = job_room_for(Mode::Fast, &topo).unwrap_or(fast);
            assert_eq!(fast.count_ones(), before, "{name}, before");
            assert_eq!(room.count_ones(), with_1, "{name}, with the switch");
            assert_eq!(room & fast, fast, "{name}: every fast processor stays");
            assert_eq!(room & lp_mask(&topo.lpe_core_lps), 0, "{name}: no low-power core");
            // With frame generation (`hybrid`), and where the player asks for another placement, nothing changes.
            for mode in [Mode::Hybrid, Mode::Title, Mode::Free] {
                assert_eq!(job_room_for(mode, &topo), None, "{name} {mode:?}");
            }
        }
        // One kind of core.
        for cores in [4, 6, 8] {
            let topo = classify_topology(&made_up(cores, true, 0, 0));
            assert_eq!(job_room_for(Mode::Fast, &topo), None, "{cores}");
        }
    }

    #[test]
    fn only_job_and_background_threads_leave_the_fast_cores() {
        const ANY: usize = 0xFFF;
        for (thread, mask, priority, leaves) in [
            ("job threads", 0x00FF, 0, true),
            ("job threads without the priority cap", 0x00FF, 2, true),
            ("the sound mixer among the job pools", 0x00FF, 15, false),
            ("recording", 0x1F00, 0, false),
            ("update, on itself", 0x1F00, 15, false),
            ("render", ANY, 0, false),
            ("submit", ANY, 15, false),
            ("sound", 0x3F00, 15, false),
            ("sound timer", 0x3F00, 0, false),
            ("sound, pinned", 1 << 13, 15, false),
            ("streaming", ANY, -1, true),
            ("films", 0x3FFF, -1, true),
        ] {
            assert_eq!(may_leave_fast_cores(mask, Some(priority), 12), leaves, "{thread}");
        }
        // A priority Windows would not tell: held, as before.
        assert!(!may_leave_fast_cores(0x00FF, None, 12));
        // With eight processors render's "any" is the job pool's mask.
        assert_eq!(title_mask_of_all(8), 0x00FF);
        assert!(!may_leave_fast_cores(0x00FF, Some(0), 8));
        assert!(may_leave_fast_cores(0x00FF, Some(-1), 8));
    }

    #[test]
    fn uniform_and_two_group_processors_keep_every_mask() {
        let eight = classify_topology(&made_up(8, false, 0, 0));
        let mut two_groups = made_up(32, true, 0, 0);
        two_groups.extend(made_up(32, true, 0, 0).into_iter().map(|e| CpuSetEntry { id: e.id + 64, group: 1, ..e }));
        let two_groups = classify_topology(&two_groups);
        assert_eq!(two_groups.logical_count, 128);
        for topo in [&eight, &two_groups] {
            assert!(!topo.is_hybrid);
            for mask in CONSOLE_POOLS.into_iter().chain([1, 1 << 13, 0]) {
                assert_eq!(widened(topo, mask), mask);
            }
        }
        // A made-up hybrid with its E-cores in a second group: a mask names group 0 only.
        let mut split = made_up(8, true, 0, 0);
        split.extend((0..16u8).map(|e| CpuSetEntry {
            id: 512 + u32::from(e),
            group: 1,
            logical_processor: e,
            core_index: e,
            last_level_cache: 0,
            efficiency_class: 1,
        }));
        let split = classify_topology(&split);
        assert!(split.is_hybrid && split.e_core_lps.is_empty());
        for mask in CONSOLE_POOLS {
            let to = widened(&split, mask);
            assert_eq!(to & !0xFFFF, 0, "{mask:#x}");
            assert!(to.count_ones() >= mask.count_ones(), "{mask:#x}");
        }
    }

    #[test]
    fn dual_ccd_x3d_and_single_ccd_classification() {
        let sets = synthetic_ryzen_9955hx3d();
        let asym = [(96 << 20, 0x0000_FFFFu64), (32 << 20, 0xFFFF_0000u64)];
        let ccd = classify_ccd_topology(&sets, &asym);
        assert!(ccd.is_dual_ccd);
        assert!(ccd.asymmetric_l3);
        assert_eq!(ccd.ccd0_mask, 0x0000_FFFF);
        assert_eq!(ccd.ccd1_mask, 0xFFFF_0000);
        assert_eq!(ccd.ccd0_primary_sets.len(), 8);

        // Swapped BIOS enumeration (96 MiB on second LLC group): still picks 96 MiB as CCD0.
        let swapped = [(32 << 20, 0x0000_FFFFu64), (96 << 20, 0xFFFF_0000u64)];
        let ccd_swapped = classify_ccd_topology(&sets, &swapped);
        assert!(ccd_swapped.is_dual_ccd);
        assert!(ccd_swapped.asymmetric_l3);
        assert_eq!(ccd_swapped.ccd0_mask, 0xFFFF_0000);
        assert_eq!(ccd_swapped.ccd1_mask, 0x0000_FFFF);

        // Uniform L3 under VBS/HVCI still detects dual CCD for explicit VICTORY_X3D_CCD_PIN=1.
        let uniform = [(32 << 20, 0x0000_FFFFu64), (32 << 20, 0xFFFF_0000u64)];
        let ccd_uni = classify_ccd_topology(&sets, &uniform);
        assert!(ccd_uni.is_dual_ccd);
        assert!(!ccd_uni.asymmetric_l3);
        assert_eq!(ccd_uni.ccd0_mask, 0x0000_FFFF);

        // Single-CCD Ryzen 9800X3D is neither hybrid nor dual-CCD.
        let s9800 = synthetic_ryzen_9800x3d();
        assert!(!classify_topology(&s9800).is_hybrid);
        assert!(!classify_ccd_topology(&s9800, &[(96 << 20, 0xFFFF)]).is_dual_ccd);

        // select_better_mask picks CCD0 on dual-CCD X3D.
        let cores_16c: Vec<(u8, u64)> = (0..16).map(|c| (0u8, 0b11u64 << (2 * c))).collect();
        assert_eq!(select_better_mask(&cores_16c, &asym), Some(0x0000_FFFF));

        // Console mask unpacking on 16c vs 8c.
        let mapped_16 = select_physical_cores(&cores_16c);
        assert_eq!(unpack_console_mask(&mapped_16, 0x1F00), Placed::Host(0x03FF_0000));
        let cores_8c: Vec<(u8, u64)> = (0..8).map(|c| (0u8, 0b11u64 << (2 * c))).collect();
        let mapped_8 = select_physical_cores(&cores_8c);
        assert_eq!(mapped_8, Err(NoCores::Few(8)));
        assert_eq!(unpack_console_mask(&mapped_8, 0x1F00), Placed::Dropped);
        assert_eq!(listed(0x1F00), "8-12");
    }

    #[test]
    fn live_host_cpu_sets_never_mutate_process_affinity() {
        let before = process_affinity_mask().expect("process affinity mask");
        let entries = query_system_cpu_sets();
        assert!(!entries.is_empty(), "host OS must report CPU sets");
        let topo = classify_topology(&entries);
        assert_eq!(topo.is_hybrid, !topo.is_non_hybrid);
        assert_eq!(topo.logical_count, entries.len());
        let after = process_affinity_mask().expect("process affinity mask");
        assert_eq!(before, after);
    }

    #[cfg(target_arch = "x86_64")]
    fn read_mxcsr() -> u32 {
        let mut csr = 0u32;
        // SAFETY: reads this thread's SSE control word.
        unsafe { std::arch::asm!("stmxcsr [{}]", in(reg) &raw mut csr, options(nostack)) };
        csr
    }

    #[cfg(target_arch = "x86_64")]
    extern "system" fn report_mxcsr(out: *mut c_void) -> u32 {
        // A subnormal times one: kept with FTZ|DAZ off, flushed to zero with them on.
        let tiny = std::hint::black_box(f32::from_bits(1));
        let csr = read_mxcsr();
        let prod = (tiny * std::hint::black_box(1.0f32)).to_bits();
        // SAFETY: the test passes a `[u32; 2]` that outlives the thread.
        unsafe { out.cast::<[u32; 2]>().write([csr, prod]) };
        7
    }

    #[test]
    fn an_ended_threads_id_is_no_longer_protected() {
        let mut protected = ProtectedTids { tids: BTreeMap::new(), registered: 0 };
        let ids = |p: &ProtectedTids| p.tids.keys().copied().collect::<Vec<_>>();
        protected.register(4);
        protected.register(8);
        protected.register(16);
        let before = protected.registered;
        // Made after the list of threads was taken, one with an ended thread's id.
        protected.register(12);
        protected.register(8);
        protected.forget_ended(&BTreeSet::from([16]), before);
        assert_eq!(ids(&protected), [8, 12, 16]);
        // At the next look all of them were there to be seen.
        let before = protected.registered;
        protected.forget_ended(&BTreeSet::from([12]), before);
        assert_eq!(ids(&protected), [12]);
        // No list: none forgotten.
        protected.forget_ended(&BTreeSet::new(), before);
        assert_eq!(ids(&protected), [12]);
    }

    /// A title thread created via `CreateThread` starts with MXCSR `FTZ|DAZ`
    /// enabled (preserving existing exception masks), receives its parameter,
    /// and returns its exit code.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn title_threads_flush_denormals() {
        let mut seen = [0u32; 2];
        let thread = CreateThread(
            std::ptr::null(),
            0,
            report_mxcsr as *const c_void,
            (&raw mut seen).cast(),
            0,
            std::ptr::null_mut(),
        );
        assert!(!thread.is_null());
        let wait =
            host!("kernel32.dll", "WaitForSingleObject": extern "system" fn(*mut c_void, u32) -> u32);
        let code =
            host!("kernel32.dll", "GetExitCodeThread": extern "system" fn(*mut c_void, *mut u32) -> i32);
        assert_eq!(wait(thread, 10_000), 0);
        let mut exit = 0;
        assert!(code(thread, &mut exit) != 0);
        assert_eq!(exit, 7);
        assert_eq!(seen[0] & FTZ_DAZ, FTZ_DAZ, "mxcsr {:#x}", seen[0]);
        assert_eq!(seen[0] & 0x1F80, 0x1F80, "exception masks preserved {:#x}", seen[0]);
        assert_eq!(seen[1], 0, "the denormal was kept");
        host!("kernel32.dll", "CloseHandle": extern "system" fn(*mut c_void) -> i32)(thread);
    }

    #[test]
    fn e_core_offload_gating_and_runtime_thread_classifier() {
        // Environment opt-out parsing: default ON, disabled by 0/off/false/no.
        assert!(parse_e_core_offload_enabled(None));
        assert!(parse_e_core_offload_enabled(Some("")));
        assert!(parse_e_core_offload_enabled(Some("1")));
        assert!(!parse_e_core_offload_enabled(Some("0")));
        assert!(!parse_e_core_offload_enabled(Some("off")));
        assert!(!parse_e_core_offload_enabled(Some("FALSE")));
        assert!(!parse_e_core_offload_enabled(Some("no")));

        let no_ccd = classify_ccd_topology(&[], &[]);

        // Ultra 9 185H (6P + 8E + 2LP-E): selects 8 compute-tile E-cores, never LP-E.
        let u185h = classify_topology(&synthetic_ultra_9_185h_3tier());
        let selected = select_background_offload_sets(&u185h, &no_ccd, Mode::Fast, false, true);
        assert_eq!(selected, Some(u185h.e_core_sets.as_slice()));
        assert_eq!(selected.unwrap().len(), 8);
        // XIAOHU_TEX_WORKER_ROOM: fast and slow cores, never low-power ones; any where all are alike.
        let room = texture_room_sets(&u185h).expect("a processor with slow cores");
        assert_eq!(room.len(), u185h.p_core_sets.len() + u185h.e_core_sets.len());
        assert_eq!(texture_room_sets(&classify_topology(&synthetic_ryzen_9955hx3d())), None);
        for lpe in &u185h.lpe_core_sets {
            assert!(!selected.unwrap().contains(lpe), "LP-E set {lpe} must be excluded");
            assert!(!room.contains(lpe), "LP-E set {lpe} must be excluded");
        }
        // Opt-out or Mode::Free disables offloading.
        assert_eq!(select_background_offload_sets(&u185h, &no_ccd, Mode::Fast, false, false), None);
        assert_eq!(select_background_offload_sets(&u185h, &no_ccd, Mode::Free, false, true), None);

        // Tiny hybrid CPU with 3 compute-tile E-cores + 2 LP-E (< 4 E-cores): gated off!
        let mut tiny_hybrid = Vec::new();
        for lp in 0..8u8 {
            tiny_hybrid.push(CpuSetEntry {
                id: 256 + u32::from(lp),
                group: 0,
                logical_processor: lp,
                core_index: lp / 2,
                last_level_cache: 0,
                efficiency_class: 2,
            });
        }
        for e in 0..3u8 {
            tiny_hybrid.push(CpuSetEntry {
                id: 264 + u32::from(e),
                group: 0,
                logical_processor: 8 + e,
                core_index: 4 + e,
                last_level_cache: 0,
                efficiency_class: 1,
            });
        }
        for lpe in 0..2u8 {
            tiny_hybrid.push(CpuSetEntry {
                id: 267 + u32::from(lpe),
                group: 0,
                logical_processor: 11 + lpe,
                core_index: 7 + lpe,
                last_level_cache: 1,
                efficiency_class: 0,
            });
        }
        let tiny_topo = classify_topology(&tiny_hybrid);
        assert!(tiny_topo.is_hybrid);
        assert_eq!(tiny_topo.e_core_sets.len(), 3);
        assert_eq!(tiny_topo.lpe_core_sets.len(), 2);
        assert_eq!(
            select_background_offload_sets(&tiny_topo, &no_ccd, Mode::Fast, false, true),
            None,
            "fewer than 4 compute-tile E-cores must not enable E-core offload"
        );

        // Adding a 4th compute-tile E-core crosses the >= 4 threshold.
        tiny_hybrid.push(CpuSetEntry {
            id: 269,
            group: 0,
            logical_processor: 13,
            core_index: 9,
            last_level_cache: 0,
            efficiency_class: 1,
        });
        let four_e_topo = classify_topology(&tiny_hybrid);
        assert_eq!(four_e_topo.e_core_sets.len(), 4);
        assert_eq!(
            select_background_offload_sets(&four_e_topo, &no_ccd, Mode::Hybrid, false, true),
            Some(four_e_topo.e_core_sets.as_slice())
        );

        // Dual-CCD X3D offload onto CCD1 when asymmetric L3 or x3d_ccd_pin is active.
        let r9_entries = synthetic_ryzen_9955hx3d();
        let r9_topo = classify_topology(&r9_entries);
        let r9_asym = classify_ccd_topology(&r9_entries, &[(96 << 20, 0xFFFF), (32 << 20, 0xFFFF_0000)]);
        assert_eq!(
            select_background_offload_sets(&r9_topo, &r9_asym, Mode::Fast, false, true),
            Some(r9_asym.ccd1_sets.as_slice())
        );
        assert_eq!(
            select_background_offload_sets(&r9_topo, &r9_asym, Mode::Fast, false, false),
            None
        );
        let r9_uniform = classify_ccd_topology(&r9_entries, &[(32 << 20, 0xFFFF), (32 << 20, 0xFFFF_0000)]);
        assert_eq!(select_background_offload_sets(&r9_topo, &r9_uniform, Mode::Fast, false, true), None);
        assert_eq!(
            select_background_offload_sets(&r9_topo, &r9_uniform, Mode::Fast, true, true),
            Some(r9_uniform.ccd1_sets.as_slice())
        );

        // Single-CCD Ryzen 9800X3D gets no offload sets.
        let s9800 = synthetic_ryzen_9800x3d();
        let t9800 = classify_topology(&s9800);
        let c9800 = classify_ccd_topology(&s9800, &[(96 << 20, 0xFFFF)]);
        assert_eq!(select_background_offload_sets(&t9800, &c9800, Mode::Fast, true, true), None);

        // Runtime compile thread classifier checks.
        assert!(should_offload_runtime_thread(Some("D3D Background Thread"), None, 0));
        assert!(should_offload_runtime_thread(Some("D3D12 Background Compile"), Some("ntdll.dll"), -1));
        assert!(should_offload_runtime_thread(None, Some("d3d12core.dll"), 0));
        assert!(should_offload_runtime_thread(None, Some("NVWGF2UMX.DLL"), 0));
        assert!(should_offload_runtime_thread(None, Some("atidxx64.dll"), -2));
        assert!(should_offload_runtime_thread(None, Some("igd12umd64.dll"), 0));
        // Protected names and elevated priorities must never be steered.
        assert!(!should_offload_runtime_thread(Some("xiaohu-submit"), Some("d3d12core.dll"), 0));
        assert!(!should_offload_runtime_thread(Some("Audio Render"), Some("nvwgf2umx.dll"), 0));
        assert!(!should_offload_runtime_thread(Some("DXGI Present"), Some("d3d12core.dll"), 0));
        assert!(!should_offload_runtime_thread(Some("D3D Background Thread"), Some("d3d12core.dll"), 2));
        assert!(!should_offload_runtime_thread(None, Some("nvwgf2umx.dll"), 1));
        assert!(!should_offload_runtime_thread(None, Some("nvwgf2umx.dll"), 15));
        assert!(!should_offload_runtime_thread(None, Some("nvwgf2umx.dll"), i32::MAX));
        assert!(!should_offload_runtime_thread(None, Some("kernel32.dll"), 0));
    }

    #[test]
    fn driver_bg_switch_words_and_masks_parse() {
        assert_eq!(parse_driver_bg(None), Ok(DriverBg::Off));
        assert_eq!(parse_driver_bg(Some(" ")), Ok(DriverBg::Off));
        assert_eq!(parse_driver_bg(Some("off")), Ok(DriverBg::Off));
        assert_eq!(parse_driver_bg(Some("0")), Ok(DriverBg::Off));
        assert_eq!(parse_driver_bg(Some("0x0")), Ok(DriverBg::Off));
        assert_eq!(parse_driver_bg(Some("Last-CPU ")), Ok(DriverBg::LastCpu));
        assert_eq!(parse_driver_bg(Some("last-core")), Ok(DriverBg::LastCore));
        assert_eq!(parse_driver_bg(Some(" Quarter")), Ok(DriverBg::Quarter));
        assert_eq!(parse_driver_bg(Some("ecores")), Ok(DriverBg::ECores));
        assert_eq!(parse_driver_bg(Some("E-Cores")), Ok(DriverBg::ECores));
        assert_eq!(parse_driver_bg(Some("idle")), Ok(DriverBg::Idle));
        assert_eq!(parse_driver_bg(Some("0x80")), Ok(DriverBg::Mask(0x80)));
        assert_eq!(parse_driver_bg(Some("C0")), Ok(DriverBg::Mask(0xC0)));
        assert!(parse_driver_bg(Some("fast")).is_err());
        assert!(parse_driver_bg(Some("0x1_0000_0000_0000_0000")).is_err());
    }

    #[test]
    fn driver_bg_mask_on_a_limited_ryzen_9800x3d() {
        let cpus = synthetic_ryzen_9800x3d();
        // The bench: the process limited to 4 cores / 8 logical processors.
        let allowed = 0xFF;
        assert_eq!(driver_bg_mask(DriverBg::Off, allowed, &cpus), None);
        assert_eq!(driver_bg_mask(DriverBg::Idle, allowed, &cpus), None);
        assert_eq!(driver_bg_mask(DriverBg::LastCpu, allowed, &cpus), Some(0x80));
        assert_eq!(driver_bg_mask(DriverBg::LastCore, allowed, &cpus), Some(0xC0));
        // A quarter: one core of four, two of eight, never less than one.
        assert_eq!(driver_bg_mask(DriverBg::Quarter, allowed, &cpus), Some(0xC0));
        assert_eq!(driver_bg_mask(DriverBg::Quarter, 0xFFFF, &cpus), Some(0xF000));
        assert_eq!(driver_bg_mask(DriverBg::Quarter, 0xF, &cpus), Some(0xC));
        assert_eq!(driver_bg_mask(DriverBg::Quarter, 0x3, &cpus), None);
        assert_eq!(driver_bg_mask(DriverBg::Quarter, allowed, &[]), Some(0x80));
        // Not hybrid: ecores is the last core.
        assert_eq!(driver_bg_mask(DriverBg::ECores, allowed, &cpus), Some(0xC0));
        assert_eq!(driver_bg_mask(DriverBg::Mask(0x80), allowed, &cpus), Some(0x80));
        // Outside the process's processors: clipped, or left alone when nothing is left.
        assert_eq!(driver_bg_mask(DriverBg::Mask(0x180), allowed, &cpus), Some(0x80));
        assert_eq!(driver_bg_mask(DriverBg::Mask(0xFF00), allowed, &cpus), None);
        // The whole machine.
        assert_eq!(driver_bg_mask(DriverBg::LastCore, 0xFFFF, &cpus), Some(0xC000));
        // Only one sibling of the last core is the process's.
        assert_eq!(driver_bg_mask(DriverBg::LastCore, 0x7F, &cpus), Some(0x40));
    }

    #[test]
    fn driver_bg_mask_never_empties_or_spans_a_tiny_process() {
        let cpus = synthetic_ryzen_9800x3d();
        assert_eq!(driver_bg_mask(DriverBg::LastCpu, 0, &cpus), None);
        // One processor: nothing narrower exists.
        assert_eq!(driver_bg_mask(DriverBg::LastCpu, 0x1, &cpus), None);
        assert_eq!(driver_bg_mask(DriverBg::LastCore, 0x1, &cpus), None);
        // One core (two siblings): last-core is all of it, last-cpu one sibling.
        assert_eq!(driver_bg_mask(DriverBg::LastCore, 0x3, &cpus), None);
        assert_eq!(driver_bg_mask(DriverBg::LastCpu, 0x3, &cpus), Some(0x2));
        // A mask equal to the process's changes nothing.
        assert_eq!(driver_bg_mask(DriverBg::Mask(0xFF), 0xFF, &cpus), None);
        // No CPU-set data: last-core falls back to the last processor.
        assert_eq!(driver_bg_mask(DriverBg::LastCore, 0xFF, &[]), Some(0x80));
        assert_eq!(driver_bg_mask(DriverBg::ECores, 0xFF, &[]), Some(0x80));
        for allowed in 1..=0xFFu64 {
            for wanted in [DriverBg::LastCpu, DriverBg::LastCore, DriverBg::ECores, DriverBg::Mask(0xA5)] {
                if let Some(mask) = driver_bg_mask(wanted, allowed, &cpus) {
                    assert!(mask != 0 && mask & !allowed == 0 && mask != allowed, "{wanted:?} {allowed:#x} {mask:#x}");
                }
            }
        }
    }

    #[test]
    fn driver_bg_mask_ecores_on_intel_hybrid() {
        // i7-13700K: P-core LPs 0..15, E-cores 16..23.
        let cpus = synthetic_i7_13700k();
        assert_eq!(driver_bg_mask(DriverBg::ECores, 0xFF_FFFF, &cpus), Some(0xFF_0000));
        // Only some E-cores are the process's.
        assert_eq!(driver_bg_mask(DriverBg::ECores, 0x30_FFFF, &cpus), Some(0x30_0000));
        // No E-core is the process's: the last P-core instead.
        assert_eq!(driver_bg_mask(DriverBg::ECores, 0xFFFF, &cpus), Some(0xC000));
        assert_eq!(driver_bg_mask(DriverBg::Quarter, 0xFF_FFFF, &cpus), Some(0xFF_0000));
        assert_eq!(driver_bg_mask(DriverBg::Quarter, 0xFFFF, &cpus), Some(0xF000));
        // Core Ultra 9 185H: compute-tile E-cores, never the SoC LP-E cores.
        let ultra = synthetic_ultra_9_185h_3tier();
        let topo = classify_topology(&ultra);
        let all = lp_mask(&topo.p_core_lps) as u64 | lp_mask(&topo.e_core_lps) as u64 | lp_mask(&topo.lpe_core_lps) as u64;
        let e = driver_bg_mask(DriverBg::ECores, all, &ultra).unwrap();
        assert_eq!(e, lp_mask(&topo.e_core_lps) as u64);
        assert_eq!(e & lp_mask(&topo.lpe_core_lps) as u64, 0);
    }

    #[test]
    fn driver_bg_thread_names() {
        assert!(is_driver_bg_thread_name("D3D Background Thread 0"));
        assert!(is_driver_bg_thread_name("d3d background thread 12"));
        assert!(!is_driver_bg_thread_name("D3D12 Shader Compiler"));
        assert!(!is_driver_bg_thread_name("D3D Backgr"));
        assert!(!is_driver_bg_thread_name("xiaohu-driver-bg"));
        assert!(!is_driver_bg_thread_name("ÄÄÄÄÄÄÄÄÄÄÄÄÄÄÄÄÄÄÄÄÄÄ"));
    }
}

#[cfg(test)]
mod symmetric_l3_tests {
    use super::{
        CONSOLE_PROCESSORS, CREATE_SUSPENDED, Mode, largest_cache_mask, largest_cache_mask_with,
        parse_mode_with_hybrid, parse_symmetric_ccd_pin_enabled, resume_created_thread,
        select_better_mask_with,
    };
    use std::ffi::c_void;
    use std::ffi::OsStr;

    const FIRST: u64 = 0xffff;
    const SECOND: u64 = 0xffff_0000;

    fn cache(mask: u64) -> Vec<u8> {
        let mut entry = vec![0; 56];
        entry[8] = 3;
        entry[12..16].copy_from_slice(&(32u32 << 20).to_le_bytes());
        entry[40..48].copy_from_slice(&mask.to_le_bytes());
        entry
    }

    #[test]
    fn recording_count_requires_complete_cache_data_and_respects_available_fast_cores() {
        let mut cores: Vec<_> = (0..16).map(|i| (1, 3u64 << (2 * i))).collect();
        let system = FIRST | SECOND;
        let count = |entries, allowed| {
            super::fast_cores_from_description(&cores, entries, system, allowed, true)
        };
        assert_eq!(count(None, FIRST), None);
        assert_eq!(count(Some(vec![cache(FIRST), vec![0; 55]]), FIRST), None);
        assert_eq!(count(Some(vec![cache(FIRST)]), FIRST), None);
        let both = || Some(vec![cache(FIRST), cache(SECOND)]);
        assert_eq!(count(both(), system), Some(8));
        assert_eq!(count(both(), SECOND), Some(8));

        cores.truncate(8);
        cores.extend((16..32).map(|i| (0, 1u64 << i)));
        for (allowed, expected) in [(SECOND, 0), (FIRST, 8)] {
            let fast = super::fast_cores_from_description(
                &cores, Some(vec![cache(system)]), system, allowed, true,
            );
            assert_eq!(fast, Some(expected));
        }

        // Of the hybrid policies, only two let recording threads onto efficiency cores.
        for (policy, slow) in [
            (super::HybridPoolsPolicy::Legacy, true),
            (super::HybridPoolsPolicy::Wide, true),
            (super::HybridPoolsPolicy::PcoreFirst, false),
            (super::HybridPoolsPolicy::Soft, false),
        ] {
            assert_eq!(super::recorders_may_use_e_cores(policy), slow, "{policy:?}");
        }

        // Single-L3 domain parser rejects missing, truncated, or multi-group cache entries.
        let single_l3 = |entries, allowed, bound| {
            super::fast_l3_domain_from_raw_cache(&cores, entries, system, allowed, bound)
        };
        assert_eq!(single_l3(None, system, None), None);
        assert_eq!(single_l3(Some(vec![]), system, None), None);
        assert_eq!(single_l3(Some(vec![vec![0; 55]]), system, None), None);
        let mut multi_group = cache(system);
        multi_group[38..40].copy_from_slice(&2u16.to_le_bytes());
        assert_eq!(single_l3(Some(vec![multi_group]), system, None), None);
        assert_eq!(
            single_l3(Some(vec![cache(system)]), FIRST, None),
            Some(super::FastL3Domain { cores: 8, threads: 16 })
        );
        assert_eq!(
            single_l3(Some(vec![cache(system)]), 0x5555, None),
            Some(super::FastL3Domain { cores: 8, threads: 8 })
        );
    }

    #[test]
    fn recording_cores_follow_class_cache_and_process_affinity() {
        let recording = |cores: &[(u8, u64)], system, entries| {
            super::fast_cores_from_description(cores, Some(entries), system, system, false)
        };
        // Six SMT P-cores, eight E-cores and two low-power E-cores outside L3.
        let mut hybrid: Vec<_> = (0..6).map(|i| (2, 3u64 << (2 * i))).collect();
        hybrid.extend((12..20).map(|i| (1, 1u64 << i)));
        hybrid.extend((20..22).map(|i| (0, 1u64 << i)));
        assert_eq!(recording(&hybrid, 0x3f_ffff, vec![cache(0x0f_ffff)]), Some(6));
        assert_eq!(recording(&hybrid, 0x3f_ffff, vec![cache(0x3f_ffff)]), Some(6));
        // Four single-threaded P-cores and four low-power E-cores.
        let mobile: Vec<_> = (0..8).map(|i| (u8::from(i < 4), 1u64 << i)).collect();
        assert_eq!(recording(&mobile, 0xff, vec![cache(0x0f)]), Some(4));
        assert_eq!(recording(&mobile, 0xff, vec![cache(0x07)]), None);
        assert_eq!(recording(&mobile, 0xff, vec![]), Some(4));

        let count = |p: usize, e: usize, caches: &[(u64, u64)], allowed: u64, pin_ccd: bool| {
            let mut cores: Vec<_> = (0..p).map(|i| (1, 3u64 << (2 * i))).collect();
            cores.extend((0..e).map(|i| (0, 1u64 << (2 * p + i))));
            let title = super::select_better_mask_with(&cores, caches, pin_ccd).unwrap();
            super::physical_count(&cores, title & allowed, (1 << (2 * p + e)) - 1)
        };
        for (p, e) in [(4, 0), (6, 0), (8, 0), (6, 8), (8, 16)] {
            assert_eq!(count(p, e, &[], u64::MAX, false), Some(p));
        }
        let x3d = [(32, 0xffff), (96, 0xffff0000)];
        let symmetric = [(32, 0xffff), (32, 0xffff0000)];
        assert_eq!(count(16, 0, &x3d, u64::MAX, false), Some(8));
        assert_eq!(count(16, 0, &symmetric, u64::MAX, false), Some(16));
        assert_eq!(count(16, 0, &symmetric, u64::MAX, true), Some(8));
        assert_eq!(count(16, 0, &x3d, 0x0aaaffff, false), Some(6));
        assert_eq!(count(8, 16, &[], 0xffff00aa, false), Some(4));
        assert_eq!(count(8, 16, &[], 0xffff0000, false), Some(0));
        assert_eq!(super::physical_count(&[(1, 3)], 3, 15), None);
        assert_eq!(super::physical_count(&[(1, 3), (1, 2)], 3, 3), None);
    }

    #[test]
    fn cores_mode_reads_each_word_whatever_its_case() {
        let mode = |v: &str| parse_mode_with_hybrid(Some(OsStr::new(v)), false);
        assert_eq!(parse_mode_with_hybrid(None, false), Mode::Fast, "unset");
        assert_eq!(mode("fast"), Mode::Fast);
        assert_eq!(mode("title"), Mode::Title);
        assert_eq!(mode("free"), Mode::Free);
        assert_eq!(mode("FREE"), Mode::Free);
        assert_eq!(mode(" Title\r"), Mode::Title);
        assert_eq!(parse_mode_with_hybrid(Some(OsStr::new("HYBRID")), true), Mode::Hybrid);
    }

    #[test]
    fn cores_mode_reads_empty_and_other_values_as_fast() {
        let mode = |v: &str| parse_mode_with_hybrid(Some(OsStr::new(v)), false);
        for value in ["", " ", "fre", "freely", "1"] {
            assert_eq!(mode(value), Mode::Fast, "{value:?}");
        }
    }

    #[test]
    fn failed_resume_terminates_and_closes_the_new_thread() {
        let thread = std::ptr::NonNull::<c_void>::dangling().as_ptr();
        let mut terminated = std::ptr::null_mut();
        let mut closed = std::ptr::null_mut();
        assert!(!resume_created_thread(
            thread,
            0,
            |_| u32::MAX,
            |handle| terminated = handle,
            |handle| closed = handle,
        ));
        assert_eq!(terminated, thread);
        assert_eq!(closed, thread);
    }

    #[test]
    fn caller_suspended_threads_are_not_resumed_or_closed() {
        let thread = std::ptr::NonNull::<c_void>::dangling().as_ptr();
        assert!(resume_created_thread(
            thread,
            CREATE_SUSPENDED,
            |_| panic!("a caller-suspended thread must stay suspended"),
            |_| panic!("a caller-suspended thread must not be terminated"),
            |_| panic!("a caller-suspended thread must stay open"),
        ));
    }

    #[test]
    fn legacy_and_current_single_group_cache_records_are_usable() {
        let first: u64 = 0xffff;
        let mut entry = [0u8; 56];
        entry[8] = 3;
        entry[40..48].copy_from_slice(&first.to_le_bytes());
        for groups in [1u16, 2, 0] {
            entry[38..40].copy_from_slice(&groups.to_le_bytes());
            assert_eq!(super::single_group_cache(&entry), groups < 2, "{groups}");
        }
        entry[16] = 1;
        assert!(!super::single_group_cache(&entry));
    }

    #[test]
    fn both_cache_orders_and_both_chiplet_layouts_pick_large_l3_first_with_one_sibling_per_core() {
        let first: u64 = 0xffff;
        let second: u64 = 0xffff_0000;
        let cores: Vec<_> = (0..16).rev().map(|i| (0, 3 << (2 * i))).collect();
        for (big, small, large_cpus, small_cpus) in [
            (first, second, 0x5555, 0x5555_0000),
            (second, first, 0x5555_0000, 0x5555),
        ] {
            let a = (96 << 20, big);
            let b = (32 << 20, small);
            for caches in [[a, b], [b, a]] {
                for pin in [true, false] {
                    let p = super::select_placement(&cores, &caches, Mode::Fast, pin).unwrap();
                    assert_eq!(p.title, big);
                    assert_eq!(p.preload_large, large_cpus);
                    assert_eq!(p.preload_small, small_cpus);
                }
                for mode in [Mode::Hybrid, Mode::Title, Mode::Free] {
                    assert!(super::select_placement(&cores, &caches, mode, true).is_none());
                }
            }
        }
    }

    #[test]
    fn preload_still_prefers_larger_l3_domain_when_fastest_class_is_on_smaller_cache() {
        let first: u64 = 0xffff;
        let second: u64 = 0xffff_0000;
        let caches = [(96 << 20, first), (32 << 20, second)];
        let mut cores: Vec<_> = (0..8)
            .flat_map(|i| [(0, 0x101 << i), (0, 0x101_0000 << i)])
            .collect();
        cores[1].0 = 1;
        let p = super::select_placement(&cores, &caches, Mode::Fast, true).unwrap();
        assert_eq!(p.title, 0x101_0000);
        assert_eq!(p.preload_large, 0xff);
        assert_eq!(p.preload_small, 0xff_0000);
    }

    #[test]
    fn incomplete_overlapping_or_uniform_topology_has_no_preload_processors() {
        let first: u64 = 0xffff;
        let second: u64 = 0xffff_0000;
        let cores = [(0, first), (0, second)];
        let a = (96 << 20, first);
        let b = (32 << 20, second);
        let preload = |cores: &[(u8, u64)], caches: &[(u64, u64)]| {
            let p = super::select_placement(cores, caches, Mode::Fast, true).unwrap();
            (p.preload_large, p.preload_small)
        };
        assert_eq!(preload(&cores, &[a, b]), (1, 1 << 16));
        for caches in [
            &[a][..],
            &[a, b, b],
            &[a, (a.0, second)],
            &[a, (0, second)],
            &[a, (b.0, second | 1)],
            &[a, (b.0, second & !(1 << 16))],
        ] {
            assert_eq!(preload(&cores, caches), (0, 0));
        }
        assert_eq!(preload(&cores[..1], &[a, b]), (0, 0));
        assert_eq!(preload(&[(0, first | second)], &[a, b]), (0, 0));
        assert_eq!(preload(&[(0, first), (0, second), (0, 1)], &[a, b]), (0, 0));
    }

    #[test]
    fn symmetric_l3_domains_choose_one_console_sized_domain() {
        let first = 0xffff;
        let second = 0xffff_0000;
        assert_eq!(
            largest_cache_mask(&[(32, second), (32, first)], first | second),
            first
        );
    }

    #[test]
    fn symmetric_l3_domains_smaller_than_console_keep_the_union() {
        let first = 0x0fff;
        let second = 0x0fff_0000;
        assert_eq!(
            largest_cache_mask(&[(32, first), (32, second)], first | second),
            first | second
        );
    }

    #[test]
    fn symmetric_l3_tie_uses_the_exact_console_processor_threshold() {
        let fourteen = (1u64 << CONSOLE_PROCESSORS) - 1;
        let second_fourteen = fourteen << 16;
        assert_eq!(
            largest_cache_mask(
                &[(32, second_fourteen), (32, fourteen)],
                fourteen | second_fourteen
            ),
            fourteen
        );

        let thirteen = (1u64 << (CONSOLE_PROCESSORS - 1)) - 1;
        let second_thirteen = thirteen << 16;
        assert_eq!(
            largest_cache_mask(
                &[(32, second_thirteen), (32, thirteen)],
                thirteen | second_thirteen
            ),
            thirteen | second_thirteen
        );
    }

    #[test]
    fn unequal_l3_sizes_keep_the_largest_domain() {
        let first = 0xffff;
        let second = 0xffff_0000;
        assert_eq!(
            largest_cache_mask(&[(32, first), (96, second)], first | second),
            second
        );
    }

    #[test]
    fn a_single_largest_l3_domain_keeps_existing_selection() {
        let larger_cache = 0x0fff;
        let smaller_cache = 0xffff_0000;
        assert_eq!(
            largest_cache_mask(
                &[(96, larger_cache), (32, smaller_cache)],
                larger_cache | smaller_cache
            ),
            larger_cache
        );
    }

    #[test]
    fn selected_l3_mask_is_limited_to_the_fastest_class() {
        let first = 0xffff;
        let fastest = 0x00ff;
        assert_eq!(largest_cache_mask(&[(96, first)], fastest), fastest);
    }

    #[test]
    fn no_l3_cache_data_returns_an_empty_mask() {
        assert_eq!(largest_cache_mask(&[], u64::MAX), 0);
    }

    #[test]
    fn kill_switch_restores_union_placement_and_preserves_other_topologies() {
        assert!(parse_symmetric_ccd_pin_enabled(None));
        assert!(parse_symmetric_ccd_pin_enabled(Some("")));
        assert!(parse_symmetric_ccd_pin_enabled(Some("1")));
        for off in ["0", "false", "OFF", " no "] {
            assert!(!parse_symmetric_ccd_pin_enabled(Some(off)), "{off}");
        }

        // 8-core single-CCD Ryzen: unchanged either way (all 16 LPs).
        let cores_8c: Vec<(u8, u64)> = (0..8).map(|c| (0u8, 0b11u64 << (2 * c))).collect();
        let l3_8c = [(32 << 20, 0xFFFFu64)];
        assert_eq!(select_better_mask_with(&cores_8c, &l3_8c, true), Some(0xFFFF));
        assert_eq!(select_better_mask_with(&cores_8c, &l3_8c, false), Some(0xFFFF));

        // 12-core symmetric dual-CCD Ryzen (12 LPs per CCD < 14): union either way.
        let cores_12c: Vec<(u8, u64)> = (0..12).map(|c| (0u8, 0b11u64 << (2 * c))).collect();
        let l3_12c = [(32 << 20, 0x0000_0FFFu64), (32 << 20, 0x00FF_F000u64)];
        assert_eq!(select_better_mask_with(&cores_12c, &l3_12c, true), Some(0x00FF_FFFF));
        assert_eq!(select_better_mask_with(&cores_12c, &l3_12c, false), Some(0x00FF_FFFF));

        // 16-core symmetric dual-CCD Ryzen (16 LPs per CCD >= 14): pins CCD0 when on, union when off.
        let cores_16c: Vec<(u8, u64)> = (0..16).map(|c| (0u8, 0b11u64 << (2 * c))).collect();
        let l3_16c_sym = [(32 << 20, 0x0000_FFFFu64), (32 << 20, 0xFFFF_0000u64)];
        assert_eq!(select_better_mask_with(&cores_16c, &l3_16c_sym, true), Some(0x0000_FFFF));
        assert_eq!(select_better_mask_with(&cores_16c, &l3_16c_sym, false), Some(0xFFFF_FFFF));
        assert_eq!(
            largest_cache_mask_with(&l3_16c_sym, 0xFFFF_FFFF, false),
            0xFFFF_FFFF
        );

        // Dual-CCD X3D with unequal L3 (96 MiB + 32 MiB): picks V-Cache CCD either way.
        let l3_16c_x3d = [(32 << 20, 0x0000_FFFFu64), (96 << 20, 0xFFFF_0000u64)];
        assert_eq!(select_better_mask_with(&cores_16c, &l3_16c_x3d, true), Some(0xFFFF_0000));
        assert_eq!(select_better_mask_with(&cores_16c, &l3_16c_x3d, false), Some(0xFFFF_0000));

        // Intel hybrid (8P+16E sharing one L3): selects P-cores only, unchanged either way.
        let mut cores_hybrid = Vec::new();
        for p in 0..8 {
            cores_hybrid.push((1u8, 0b11u64 << (2 * p)));
        }
        for e in 0..16 {
            cores_hybrid.push((0u8, 1u64 << (16 + e)));
        }
        let l3_hybrid = [(36 << 20, 0xFFFF_FFFFu64)];
        assert_eq!(select_better_mask_with(&cores_hybrid, &l3_hybrid, true), Some(0x0000_FFFF));
        assert_eq!(select_better_mask_with(&cores_hybrid, &l3_hybrid, false), Some(0x0000_FFFF));
    }
}

#[cfg(test)]
mod x3d_ccd_pin_tests {
    use super::*;

    /// How a processor with these L3 groups (cores of two threads, MiB) is
    /// placed, as `chosen` and `background_offload_sets` do it: the mask the
    /// game is bound to and the number of processors for background work.
    fn placed(groups: &[(u8, u64)], pin: CcdPin) -> (Option<u64>, usize) {
        let (mut entries, mut caches) = (Vec::new(), Vec::new());
        let mut at = 0u8;
        for &(cores, mib) in groups {
            let first = at;
            at += 2 * cores;
            caches.push((mib << 20, (first..at).fold(0u64, |m, lp| m | (1u64 << lp))));
            entries.extend((first..at).map(|lp| CpuSetEntry {
                id: 256 + u32::from(lp),
                group: 0,
                logical_processor: lp,
                core_index: lp & !1,
                last_level_cache: first,
                efficiency_class: 0,
            }));
        }
        let all = caches.iter().fold(0u64, |m, c| m | c.1);
        let ccd = classify_ccd_topology(&entries, &caches);
        let pin = x3d_ccd_pin_fits(pin, &ccd);
        let best = select_placement(&cores_of(&entries), &caches, Mode::Fast, true).map(|p| p.title);
        let bound = with_x3d_ccd_pin(best, &ccd, pin, all).map(|m| m & all).filter(|&m| m != 0 && m != all);
        let topo = classify_topology(&entries);
        let offload = select_background_offload_sets(&topo, &ccd, Mode::Fast, pin, true);
        (bound, offload.map_or(0, <[u32]>::len))
    }

    #[test]
    fn the_launchers_pin_holds_the_game_only_to_a_group_of_console_size() {
        let free = (None, 0);
        // Processor, its groups, with the pin on every group (as before), and now.
        type Row<'a> = (&'a str, &'a [(u8, u64)], (Option<u64>, usize), (Option<u64>, usize));
        let rows: &[Row] = &[
            ("1600, 2600, 3600", &[(3, 16); 2], (Some(0x3F), 6), free),
            ("1700, 2700X, 3700X, 4800H", &[(4, 16); 2], (Some(0xFF), 8), free),
            ("3900X", &[(3, 16); 4], (Some(0x3F), 18), free),
            ("3950X", &[(4, 16); 4], (Some(0xFF), 24), free),
            ("5900X, 7900X, 9900X", &[(6, 32); 2], (Some(0xFFF), 12), free),
            ("7900X3D, sizes shown equal", &[(6, 96); 2], (Some(0xFFF), 12), free),
            ("5950X, 7950X, 9950X", &[(8, 32); 2], (Some(0xFFFF), 16), (Some(0xFFFF), 16)),
            ("7950X3D, sizes shown equal", &[(8, 96); 2], (Some(0xFFFF), 16), (Some(0xFFFF), 16)),
            ("7900X3D, 9900X3D", &[(6, 96), (6, 32)], (Some(0xFFF), 12), (Some(0xFFF), 12)),
            ("7950X3D, 9950X3D", &[(8, 96), (8, 32)], (Some(0xFFFF), 16), (Some(0xFFFF), 16)),
            ("the same, large cache second", &[(8, 32), (8, 96)], (Some(0xFFFF_0000), 16), (Some(0xFFFF_0000), 16)),
            ("5600X, 7600X, 9600X", &[(6, 32)], free, free),
            ("5800X3D, 7800X3D, 9800X3D", &[(8, 96)], free, free),
        ];
        for &(name, groups, before, now) in rows {
            assert_eq!(placed(groups, CcdPin::Always), before, "{name}, before");
            assert_eq!(placed(groups, CcdPin::On), now, "{name}, now");
        }
        // The way round for a player before this change: no pin, and no difference to now on small groups.
        for groups in [&[(3, 16); 2][..], &[(4, 16); 2], &[(3, 16); 4], &[(6, 32); 2]] {
            assert_eq!(placed(groups, CcdPin::Off), free);
        }
        // On 16 equal cores without the pin the game stays bound, but background work is not kept away from it.
        assert_eq!(placed(&[(8, 32); 2], CcdPin::Off), (Some(0xFFFF), 0));
    }

    #[test]
    fn x3d_ccd_pin_words() {
        let of = |v: &str| parse_x3d_ccd_pin(Some(std::ffi::OsStr::new(v)));
        assert_eq!(parse_x3d_ccd_pin(None), CcdPin::Off);
        for off in ["0", "", "on"] {
            assert_eq!(of(off), CcdPin::Off, "{off}");
        }
        assert_eq!(of("1"), CcdPin::On);
        assert_eq!(of("Always"), CcdPin::Always);
    }
}

#[cfg(test)]
mod affinity_mask_tests {
    use super::*;

    #[test]
    fn affinity_mask_all_modes_switch_defaults_off() {
        assert!(!parse_affinity_mask_all_modes(None));
        assert!(!parse_affinity_mask_all_modes(Some("")));
        for off in ["0", "false", "OFF", " no "] {
            assert!(!parse_affinity_mask_all_modes(Some(off)), "{off}");
        }
        for on in ["1", " 1 ", "true", "ON", "yes"] {
            assert!(parse_affinity_mask_all_modes(Some(on)), "{on}");
        }
    }

    #[test]
    fn set_thread_affinity_mask_drops_console_masks_in_fast_hybrid_and_free() {
        let slot_a = 0u8;
        let slot_b = 1u8;
        let thread_a = (&raw const slot_a).cast_mut().cast::<c_void>();
        let thread_b = (&raw const slot_b).cast_mut().cast::<c_void>();

        for mode in [Mode::Fast, Mode::Hybrid, Mode::Free] {
            for mask in [1 << 4, 0x1f00, 0xffff] {
                let action = place_affinity_mask(mode, mask, |_| {
                    unreachable!("only Title translates console masks")
                });
                assert_eq!(action, Placed::Dropped, "{mode:?} mask {mask:#x}");

                for (thread, live_mask) in [(thread_a, 0x303c03), (thread_b, 0x00ff_ffff)] {
                    let mut noted = None;
                    let returned = apply_affinity_mask(
                        thread,
                        mask,
                        action,
                        |_, _| panic!("must not pass mask through in {mode:?}"),
                        |t| {
                            assert_eq!(t, thread);
                            live_mask
                        },
                        |asked, host, done| noted = Some((asked, host, done)),
                    );
                    assert_eq!(returned, live_mask, "{mode:?} must return thread's live mask");
                    assert_eq!(noted, Some((mask as u64, None, true)));
                }
            }
        }
    }

    #[test]
    fn set_thread_affinity_mask_passes_zero_through_in_every_mode() {
        let slot = 0u8;
        let thread = (&raw const slot).cast_mut().cast::<c_void>();

        for mode in [Mode::Fast, Mode::Hybrid, Mode::Title, Mode::Free] {
            let action = place_affinity_mask(mode, 0, |_| {
                unreachable!("mask == 0 must pass through without consulting cores")
            });
            assert_eq!(action, Placed::AsItIs, "{mode:?}");

            let mut forwarded = None;
            let returned = apply_affinity_mask(
                thread,
                0,
                action,
                |t, m| {
                    forwarded = Some((t, m));
                    0
                },
                |_| panic!("mask == 0 must not fall back to current_thread_mask"),
                |_, _, _| panic!("mask == 0 must not log via said"),
            );
            assert_eq!(forwarded, Some((thread, 0)), "{mode:?}");
            assert_eq!(returned, 0, "{mode:?}");
        }
    }

    #[test]
    fn set_thread_affinity_mask_translates_drops_or_passes_through_in_title_mode() {
        let slot = 0u8;
        let thread = (&raw const slot).cast_mut().cast::<c_void>();

        let translated = place_affinity_mask(Mode::Title, 1 << 2, |asked| {
            assert_eq!(asked, 1 << 2);
            Placed::Host(0x30)
        });
        assert_eq!(translated, Placed::Host(0x30));
        for (host_prev, expected_accepted) in [(0xffffusize, true), (0usize, false)] {
            let mut forwarded = None;
            let mut noted = None;
            let returned = apply_affinity_mask(
                thread,
                1 << 2,
                translated,
                |t, m| {
                    forwarded = Some((t, m));
                    host_prev
                },
                |_| panic!("Host translation must not query current_thread_mask"),
                |asked, host, done| noted = Some((asked, host, done)),
            );
            assert_eq!(forwarded, Some((thread, 0x30)));
            assert_eq!(noted, Some((1 << 2, Some(0x30), expected_accepted)));
            assert_eq!(returned, host_prev);
        }

        let dropped = place_affinity_mask(Mode::Title, 1 << 2, |_| Placed::Dropped);
        assert_eq!(dropped, Placed::Dropped);
        let mut noted = None;
        let returned = apply_affinity_mask(
            thread,
            1 << 2,
            dropped,
            |_, _| panic!("Dropped must not call host SetThreadAffinityMask"),
            |t| {
                assert_eq!(t, thread);
                0x0fff
            },
            |asked, host, done| noted = Some((asked, host, done)),
        );
        assert_eq!(noted, Some((1 << 2, None, true)));
        assert_eq!(returned, 0x0fff);

        let all_host = 1usize << CONSOLE_PROCESSORS;
        let as_it_is = place_affinity_mask(Mode::Title, all_host, placed);
        assert_eq!(as_it_is, Placed::AsItIs);
        let mut forwarded = None;
        let returned = apply_affinity_mask(
            thread,
            all_host,
            as_it_is,
            |t, m| {
                forwarded = Some((t, m));
                0xffff
            },
            |_| panic!("AsItIs must not query current_thread_mask"),
            |_, _, _| panic!("AsItIs must not log via said"),
        );
        assert_eq!(forwarded, Some((thread, all_host)));
        assert_eq!(returned, 0xffff);
    }

    #[test]
    fn fast_mode_unions_only_eligible_largest_domains() {
        let caches = [(32, 0x03), (64, 0x1c), (128, 0xc0), (64, 0x70), (64, 0x1c)];
        assert_eq!(largest_cache_mask_with(&caches, 0x3f, false), 0x3c);
        assert_eq!(largest_cache_mask_with(&caches, 0, false), 0);
    }

    #[test]
    fn current_thread_mask_reports_live_non_zero_affinity_and_rejects_null() {
        assert_ne!(current_thread_mask(current_thread()), 0);
        assert_eq!(current_thread_mask(std::ptr::null_mut()), 0);
    }
}
