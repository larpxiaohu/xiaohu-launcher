//! Programs of ours that were put right after packs with them were made.
//!
//! A pack is made once on the player's PC, which takes minutes, and has our own programs (`shaders/replace`) as they were then. A newer one of these
//! runs in the place of the pack's without a new pack: it binds what the pack's own binds ([`declared`]), so the pack's binding data holds for it.
//! Where the pack's code declares anything else, the pack's runs. A pack made later has them itself.
//!
//! What was put right:
//! * the sorting of tiles for projected decals, translated: with waves of 32 a tile of two objects, one in its upper and one in its lower half,
//!   was taken for one, and whole squares of 8 by 8 pixels lost their stains. Ours; its source is beside it in `shaders/programs`;
//!
//! and these, from `shaders/replace` (all from NOTICE#04 0.9.0 and 0.9.1, GPL-3.0-or-later; `NOTICE.md` names who found what):
//! * the shadows of local lights, five programs: a tile's entry in the atlas and its flags reached half of the tile's pixels by luck; and
//!   (ours, not NOTICE#04's) they count the rays a light asks for through the typed view the title made of that list, where they did so raw;
//! * their two filters: the sum of nine values, where their mean was meant, does not fit the atlas's byte;
//! * the masks of materials: the surface's specular colour by the game's own curve.
//!
//! Six more run with a switch alone ([`NORMALS`], `XIAOHU_NATIVE_RAY_NORMALS=1`): they shade what the rays of the reflections hit, and find the hit triangle's
//! normal beside its structure as well as its three corners. (Ours, from `shaders/replace-normals`; the pack has those of `shaders/replace` still.)
//!
//! And one that a single kind of PC runs ([`ROUNDS_ON_RADV`]): the program that works out animation graphs in rounds. On AMD cards under
//! vkd3d-proton RADV can read old values between two rounds, which deforms faces; ours keeps the first 4096 words in group memory. Nobody
//! has seen the fault on another PC, and the pack's stays there. Its source is beside it in `shaders/programs`.
//!
//! And one that puts nothing right but takes a third of the time ([`SUN_ON_NVIDIA`], `XIAOHU_NATIVE_FAST_SUN_ALPHA=1`, off by default): the sun's
//! shadow where casters let light through in a colour (after relaymlg and recompdev 0.7.2, GPL-3.0-or-later). On NVIDIA's cards on Windows
//! alone: packs for others bind otherwise. Its source is beside it too.
//!
//! And two that stand in the place of a form of the pack's for NVIDIA's cards, not of its usual one ([`READS`], `XIAOHU_NATIVE_CULL_READS=1`, off by default):
//! the closer culling of mesh groups, with its reads of the depth pyramid asked for together. The same answer. `native/tools/cull-reads.ps1` makes them.
//!
//! And two forms of the skinned-leaf mesh shader `89a622617919c92a` (`XIAOHU_NATIVE_SHORT_LEAVES=1`, off by default): the 32-thread short-chain builds
//! (`foliage_mesh_short.hlsli`, whole and foliage-pair) standing in for the pack's 128-thread `OWN` and `OWN_PAIR` forms. `native/tools/short-leaves.ps1` makes them.
//!
//! They are made with `dxc -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -DXIAOHU_NATIVE_VIEW_HEAP_SIZE=1000000u -I shaders/replace`
//! from `shaders/replace/<hash>.compute.hlsl`, those with `.tabled` with `-DXIAOHU_NATIVE_PACK_TABLES` too, as `crates/xiaohu-native-pack/build.rs` makes them.
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};

use super::arch::{Arch, classify_adapter_description};
use crate::engine::parts::{CLOSER_PLANTS, CULL_READS, LEAF_FAR_WIND_FAST, LEAF_PIXELS_FAST, SMALL_MESHLETS, SMALL_PARTS_AT_SPEED, TRUNK_DRY_FAST, TRUNK_FAR_WIND_FAST};
use super::desc::Stage;
use super::driver_profile::NVIDIA;

const AMD: u32 = 0x1002;

/// Compute programs by hash, each in the forms a pack may have it in.
static RENEWED: [(u64, &[&[u8]]); 9] = [
    (0x002e_93a6_cc2a_a355, &[include_bytes!("../../shaders/programs/002e93a6cc2aa355.dxil")]),
    (0x07c9_3bfb_77fe_cebb, &[include_bytes!("../../shaders/programs/07c93bfb77fecebb.dxil")]),
    (0x0e64_f14f_ae06_0d04, &[include_bytes!("../../shaders/programs/0e64f14fae060d04.dxil")]),
    (0x0e90_505e_ff27_4aa4, &[include_bytes!("../../shaders/programs/0e90505eff274aa4.dxil")]),
    (0x96cc_b14e_f981_fd85, &[include_bytes!("../../shaders/programs/96ccb14ef981fd85.dxil")]),
    (0xdbdb_f362_9872_7135, &[include_bytes!("../../shaders/programs/dbdbf36298727135.dxil")]),
    (0xb1eb_5db3_61c1_0621, &[include_bytes!("../../shaders/programs/b1eb5db361c10621.tabled.dxil"), include_bytes!("../../shaders/programs/b1eb5db361c10621.dxil")]),
    (0xc078_2359_1d4c_66c0, &[include_bytes!("../../shaders/programs/c07823591d4c66c0.tabled.dxil"), include_bytes!("../../shaders/programs/c07823591d4c66c0.dxil")]),
    (0xf0c9_1b4d_2578_f5bf, &[include_bytes!("../../shaders/programs/f0c91b4d2578f5bf.tabled.dxil"), include_bytes!("../../shaders/programs/f0c91b4d2578f5bf.dxil")]),
];

/// The programs that look a hit's triangle up beside its structure, as they are since they find a normal there, too (`rt_vertices` in their sources). All of
/// them or none, for what lies there is the same for all ([`finds_normals`]). Corners they read as those before them did.
static NORMALS: [(u64, &[&[u8]]); 6] = [
    (0x08e5_0a38_1bf0_a55d, &[include_bytes!("../../shaders/programs/08e50a381bf0a55d.dxil")]),
    (0x0fa0_a1fc_b90a_8d21, &[include_bytes!("../../shaders/programs/0fa0a1fcb90a8d21.dxil")]),
    (0x381e_f164_94cc_782d, &[include_bytes!("../../shaders/programs/381ef16494cc782d.dxil")]),
    (0x41d9_4341_5588_0e8a, &[include_bytes!("../../shaders/programs/41d9434155880e8a.dxil")]),
    (0x6d7f_e774_5ab9_c6d8, &[include_bytes!("../../shaders/programs/6d7fe7745ab9c6d8.dxil")]),
    (0x8e5d_070d_8d47_93ea, &[include_bytes!("../../shaders/programs/8e5d070d8d4793ea.dxil")]),
];

/// Whether `pack` hands out every one of [`NORMALS`] as it is here. (Not one for a Radeon, whose own take a care with their rays that these do not, nor one for
/// a card without rays, nor where a folder has another program in the place of one.)
pub(super) fn finds_normals(pack: &super::pack::Pack) -> bool {
    NORMALS.iter().all(|&(hash, forms)| pack.program(hash, Stage::Compute).is_ok_and(|program| forms.iter().any(|form| **form == program.code[..])))
}

/// For AMD cards under Wine alone. (Of the size of a wave it asks nothing: it goes by the group's own numbers, and has no operation on waves.)
static ROUNDS_ON_RADV: (u64, &[&[u8]]) = (0x0aa7_9340_9479_4dbf, &[include_bytes!("../../shaders/programs/0aa7934094794dbf.dxil")]);

/// For NVIDIA's cards on Windows alone when `XIAOHU_NATIVE_FAST_SUN_ALPHA=1`, and not where the driver makes it wrong ([`sun_holds`]).
static SUN_ON_NVIDIA: (u64, &[&[u8]]) = (0xab54_55fc_6abb_804f, &[include_bytes!("../../shaders/programs/ab5455fc6abb804f.dxil")]);

/// Steady indirect-light temporal resolve (`XIAOHU_NATIVE_STEADY_INDIRECT_LIGHT=1`, off by default) and its
/// steadier foliage variant (`XIAOHU_NATIVE_STEADY_LEAVES=1`, off by default), matching the NVIDIA tabled pack.
const STEADY_LIGHT_SWITCH: &str = "XIAOHU_NATIVE_STEADY_INDIRECT_LIGHT";
const STEADY_LEAVES_SWITCH: &str = "XIAOHU_NATIVE_STEADY_LEAVES";
static STEADY_LIGHT: (u64, &[&[u8]]) = (0x34fb_51b8_a031_2e82, &[include_bytes!("../../shaders/programs/34fb51b8a0312e82.steady.tabled.dxil")]);
static STEADY_LIGHT_LEAVES: (u64, &[&[u8]]) = (0x34fb_51b8_a031_2e82, &[include_bytes!("../../shaders/programs/34fb51b8a0312e82.steady_leaves.tabled.dxil")]);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SteadyMode {
    Off,
    Standard,
    Leaves,
}

fn steady_mode_from(steady: Option<&str>, leaves: Option<&str>, half_gather: bool, radeon: bool) -> SteadyMode {
    if half_gather || radeon {
        return SteadyMode::Off;
    }
    let on = |raw: Option<&str>| raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"));
    if on(leaves) {
        SteadyMode::Leaves
    } else if on(steady) {
        SteadyMode::Standard
    } else {
        SteadyMode::Off
    }
}

fn steady_mode() -> SteadyMode {
    let half_gather = xiaohu_native_core::switch::on("XIAOHU_NATIVE_GI_HALF_GATHER") || super::faster_rays::asks("XIAOHU_NATIVE_GI_HALF_GATHER");
    steady_mode_from(
        std::env::var(STEADY_LIGHT_SWITCH).ok().as_deref(),
        std::env::var(STEADY_LEAVES_SWITCH).ok().as_deref(),
        half_gather,
        super::card::radeon().is_some(),
    )
}

/// Whether another program is in the place of 34fb51b8a0312e82 in this run. ([`super::young_light`] leaves it there.)
pub(super) fn steady_is_on() -> bool {
    steady_mode() != SteadyMode::Off
}

fn steady_for(mode: SteadyMode, hash: u64, stage: Stage, code: &[u8]) -> Option<&'static [u8]> {
    let entry = match mode {
        SteadyMode::Off => return None,
        SteadyMode::Standard => &STEADY_LIGHT,
        SteadyMode::Leaves => &STEADY_LIGHT_LEAVES,
    };
    among([entry], hash, stage, code)
}

/// Radeon-safe local-lamp shadow compute shader (`07c93bfb77fecebb`) that replaces the shared LDS wave-counter
/// atomic with `SV_GroupIndex` while keeping `careful_rays.hlsli` ray guards (`XIAOHU_NATIVE_RADEON_LAMP_WAVES=1`, off by default).
const RADEON_LAMP_WAVES_SWITCH: &str = "XIAOHU_NATIVE_RADEON_LAMP_WAVES";
static RADEON_LAMP_WAVES: (u64, &[&[u8]]) = (0x07c9_3bfb_77fe_cebb, &[include_bytes!("../../shaders/programs/07c93bfb77fecebb.radeon.dxil")]);

fn radeon_lamp_waves_from(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

fn radeon_lamp_waves_on() -> bool {
    radeon_lamp_waves_from(std::env::var(RADEON_LAMP_WAVES_SWITCH).ok().as_deref())
}

fn radeon_lamp_waves_for(enabled: bool, is_radeon: bool, hash: u64, stage: Stage, code: &[u8]) -> Option<&'static [u8]> {
    if !enabled || !is_radeon {
        return None;
    }
    among([&RADEON_LAMP_WAVES], hash, stage, code)
}

/// Of [`RENEWED`], what a pack for a Radeon has in a form of its own (`xiaohu-native-pack`, `radeon.rs`): what is here would take the care for its rays
/// away again, or the reflections' mask that goes by the whole number of the frame.
const OWN_ON_RADEON: [u64; 6] = [
    0x002e_93a6_cc2a_a355, 0x07c9_3bfb_77fe_cebb, 0x0e64_f14f_ae06_0d04, 0x96cc_b14e_f981_fd85, 0xdbdb_f362_9872_7135, 0xf0c9_1b4d_2578_f5bf,
];

/// The closer culling of mesh groups ([`super::nvidia`], `HIDDEN`), which can ask for its reads together. (Empty: not made yet.)
static READS: [(u64, &[&[u8]]); 2] = [
    (0x3b47_1c12_2be7_9b3e, &[include_bytes!("../../shaders/programs/3b471c122be79b3e.reads.dxil")]),
    (0x4fb4_1636_9fc5_0b6e, &[include_bytes!("../../shaders/programs/4fb416369fc50b6e.reads.dxil")]),
];
/// One of them has taken its place.
static READS_THERE: AtomicBool = AtomicBool::new(false);

/// Whether one of [`READS`] runs, or may.
pub(super) fn reads_together() -> bool {
    READS_THERE.load(Relaxed)
}

/// Whether they are asked for, from the start or in turns. Pipelines depend on it ([`super::prepare`]).
pub(super) fn wants_reads() -> bool {
    CULL_READS.wanted() || SMALL_MESHLETS.wanted() || SMALL_PARTS_AT_SPEED.wanted() || CLOSER_PLANTS.wanted()
}

/// Skinned foliage G-buffer mesh shader (`89a622617919c92a`) in the 32-thread short-chain form
/// (`XIAOHU_NATIVE_SHORT_LEAVES=1`, off by default), replacing the pack's 128-thread `OWN` and `OWN_PAIR` forms
/// without rebuilding `render.pack`. (Empty until `native/tools/short-leaves.ps1` makes them.)
pub(crate) const SHORT_LEAVES_SWITCH: &str = "XIAOHU_NATIVE_SHORT_LEAVES";
const SHORT_LEAVES_HASH: u64 = 0x89a6_2261_7919_c92a;
static SHORT_LEAVES_WHOLE: &[u8] = include_bytes!("../../shaders/programs/89a622617919c92a.short.dxil");
static SHORT_LEAVES_PAIR: &[u8] = include_bytes!("../../shaders/programs/89a622617919c92a.short_pair.dxil");
/// Whole (`OWN`) and pair (`OWN_PAIR`) pipeline loads that took the short-chain mesh shader, for the log.
static SHORT_LEAVES_THERE: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
static SHORT_LEAVES_WARNED: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];

fn short_leaves_from(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

fn short_leaves_wanted(said: Option<&str>, by_itself: impl FnOnce() -> bool) -> bool {
    match said.map(str::trim).filter(|s| !s.is_empty()) {
        Some(word) => short_leaves_from(Some(word)),
        None => by_itself(),
    }
}

fn wants_short_leaves() -> bool {
    short_leaves_wanted(std::env::var(SHORT_LEAVES_SWITCH).ok().as_deref(), || crate::engine::parts::saving_asked(SHORT_LEAVES_SWITCH))
}

fn short_leaves_for(enabled: bool, hash: u64, stage: Stage, form: u8, code: &[u8]) -> Option<&'static [u8]> {
    let candidate = match form {
        super::pack::OWN => SHORT_LEAVES_WHOLE,
        super::pack::OWN_PAIR => SHORT_LEAVES_PAIR,
        _ => return None,
    };
    short_leaves_match(enabled, hash, stage, code, candidate)
}

fn short_leaves_match<'a>(enabled: bool, hash: u64, stage: Stage, code: &[u8], candidate: &'a [u8]) -> Option<&'a [u8]> {
    if !enabled || hash != SHORT_LEAVES_HASH || stage != Stage::Mesh {
        return None;
    }
    let there = declared(code)?;
    if declared(candidate).as_ref() != Some(&there) || (!traces(code) && traces(candidate)) {
        return None;
    }
    let old_out = super::values::handed_on(code).ok()?;
    let new_out = super::values::handed_on(candidate).ok()?;
    (!old_out.is_empty()
        && super::values::misfit(&new_out, &old_out, true).is_none()
        && super::values::misfit(&old_out, &new_out, true).is_none())
    .then_some(candidate)
}

/// For the log: how many pipeline loads took the 32-thread short-chain skinned-leaf mesh shader.
pub(super) fn short_leaves_line() -> Option<String> {
    short_leaves_said(SHORT_LEAVES_THERE.each_ref().map(|n| n.load(Relaxed)))
}

fn short_leaves_said([whole, pair]: [u32; 2]) -> Option<String> {
    (whole + pair > 0).then(|| {
        format!(
            "skinned leaves {SHORT_LEAVES_HASH:016x}: 32-thread short-chain mesh shader in place for {whole} whole and {pair} pair pipeline loads ({SHORT_LEAVES_SWITCH}=1)"
        )
    })
}

/// Rigid (`64ea0f3428db6a24`) and skinned (`6539386abadf88c7`) foliage G-buffer pixel shaders with bit-exact
/// pre-voxel wave early-out and SM 6.6 2x2-quad early-out (`XIAOHU_NATIVE_PC_LEAF_PIXELS_FAST`, off by default),
/// replacing the pack's `OWN` and `OWN_PAIR` forms without rebuilding `render.pack`.
/// (Empty until `native/tools/leaf-pixels-fast.ps1` makes them.)
static LEAF_PIXELS_EARLY: [(u64, [&[u8]; 2]); 2] = [
    (
        0x64ea_0f34_28db_6a24,
        [
            include_bytes!("../../shaders/programs/64ea0f3428db6a24.early.dxil"),
            include_bytes!("../../shaders/programs/64ea0f3428db6a24.early_pair.dxil"),
        ],
    ),
    (
        0x6539_386a_badf_88c7,
        [
            include_bytes!("../../shaders/programs/6539386abadf88c7.early.dxil"),
            include_bytes!("../../shaders/programs/6539386abadf88c7.early_pair.dxil"),
        ],
    ),
];
/// Rigid (`47ec43235084505f`) and skinned (`b0e293b1b8fa5a77`) trunk G-buffer pixel shaders with bit-exact
/// draw-uniform dry-day wetness skip (`XIAOHU_NATIVE_PC_TRUNK_DRY_FAST`, off by default).
static TRUNK_DRY_BINS: [(u64, [&[u8]; 2]); 2] = [
    (
        0x47ec_4323_5084_505f,
        [
            include_bytes!("../../shaders/programs/47ec43235084505f.dry.dxil"),
            include_bytes!("../../shaders/programs/47ec43235084505f.dry_pair.dxil"),
        ],
    ),
    (
        0xb0e2_93b1_b8fa_5a77,
        [
            include_bytes!("../../shaders/programs/b0e293b1b8fa5a77.dry.dxil"),
            include_bytes!("../../shaders/programs/b0e293b1b8fa5a77.dry_pair.dxil"),
        ],
    ),
];
static FOLIAGE_PIXELS_LIVE: AtomicBool = AtomicBool::new(false);
static LEAF_PIXELS_THERE: [[AtomicU32; 2]; 2] = [const { [const { AtomicU32::new(0) }; 2] }; 2];
static LEAF_PIXELS_WARNED: [[AtomicBool; 2]; 2] = [const { [const { AtomicBool::new(false) }; 2] }; 2];
static LEAF_PIXELS_DRAWS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static TRUNK_DRY_THERE: [[AtomicU32; 2]; 2] = [const { [const { AtomicU32::new(0) }; 2] }; 2];
static TRUNK_DRY_WARNED: [[AtomicBool; 2]; 2] = [const { [const { AtomicBool::new(false) }; 2] }; 2];
static TRUNK_DRY_DRAWS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Rigid (`903776ba469c8bac`) and skinned (`fe660f2d6d57de76`) trunk G-buffer mesh shaders with bit-exact
/// far-trunk (`fade == 0`) fast path, static Pass-1 reuse, and wave-uniform wind-field broadcast
/// (`XIAOHU_NATIVE_PC_TRUNK_FAR_WIND_FAST`, off by default), replacing `OWN` and `OWN_PAIR` without rebuilding
/// `render.pack`. (Empty until `native/tools/trunk-far-wind-fast.ps1` makes them.)
static TRUNK_FAR_WIND: [(u64, [&[u8]; 2]); 2] = [
    (
        0x9037_76ba_469c_8bac,
        [
            include_bytes!("../../shaders/programs/903776ba469c8bac.wind.dxil"),
            include_bytes!("../../shaders/programs/903776ba469c8bac.wind_pair.dxil"),
        ],
    ),
    (
        0xfe66_0f2d_6d57_de76,
        [
            include_bytes!("../../shaders/programs/fe660f2d6d57de76.wind.dxil"),
            include_bytes!("../../shaders/programs/fe660f2d6d57de76.wind_pair.dxil"),
        ],
    ),
];
static TRUNK_FAR_WIND_LIVE: AtomicBool = AtomicBool::new(false);
static TRUNK_FAR_WIND_THERE: [[AtomicU32; 2]; 2] = [const { [const { AtomicU32::new(0) }; 2] }; 2];
static TRUNK_FAR_WIND_WARNED: [[AtomicBool; 2]; 2] = [const { [const { AtomicBool::new(false) }; 2] }; 2];
static TRUNK_FAR_WIND_DRAWS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Skinned foliage G-buffer mesh shader (`89a622617919c92a`, 128-thread `OWN`/`OWN_PAIR`) with bit-exact
/// early `visBit` skip, `pBoneBase == cBoneBase` skinning reuse, `fade == 0` fast path, static Pass-1 trunk reuse,
/// zero-amplitude micro-flutter skip, and wave-uniform wind-field broadcast (`XIAOHU_NATIVE_PC_LEAF_FAR_WIND_FAST`,
/// off by default until `native/tools/leaf-far-wind-fast.ps1` makes them).
static LEAF_FAR_WIND: (u64, [&[u8]; 2]) = (
    SHORT_LEAVES_HASH,
    [
        include_bytes!("../../shaders/programs/89a622617919c92a.wind.dxil"),
        include_bytes!("../../shaders/programs/89a622617919c92a.wind_pair.dxil"),
    ],
);
static LEAF_FAR_WIND_LIVE: AtomicBool = AtomicBool::new(false);
static LEAF_FAR_WIND_THERE: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
static LEAF_FAR_WIND_WARNED: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
static LEAF_FAR_WIND_DRAWS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Whether the early-out leaf pixel shaders are asked for (from the start or in turns). Pipelines depend on it ([`super::prepare`]).
pub(super) fn wants_leaf_pixels_fast() -> bool {
    LEAF_PIXELS_FAST.wanted()
}

/// Whether the dry-day trunk pixel shaders are asked for (from the start or in turns). Pipelines depend on it ([`super::prepare`]).
pub(super) fn wants_trunk_dry_fast() -> bool {
    TRUNK_DRY_FAST.wanted()
}

/// Whether the far-wind trunk mesh shaders are asked for (from the start or in turns). Pipelines depend on it ([`super::prepare`]).
pub(super) fn wants_trunk_far_wind_fast() -> bool {
    TRUNK_FAR_WIND_FAST.wanted()
}

/// Whether the far-wind skinned-leaf mesh shader is asked for (from the start or in turns). Pipelines depend on it ([`super::prepare`]).
pub(super) fn wants_leaf_far_wind_fast() -> bool {
    LEAF_FAR_WIND_FAST.wanted() && !wants_short_leaves()
}

/// Fast-path gate for `render/recorder.rs`: true once at least one renewed trunk or leaf wind mesh shader is in place.
#[inline]
pub(super) fn foliage_mesh_wind_live() -> bool {
    TRUNK_FAR_WIND_LIVE.load(Relaxed) || LEAF_FAR_WIND_LIVE.load(Relaxed)
}

fn trunk_far_wind_word_for(hash: Option<u64>, loaded: [bool; 2], on: bool) -> (u32, Option<bool>) {
    let Some(hash) = hash else { return (0, None) };
    if let Some(idx) = TRUNK_FAR_WIND.iter().position(|(h, _)| *h == hash)
        && loaded[idx]
    {
        return (u32::from(on), Some(on));
    }
    (0, None)
}

fn leaf_far_wind_word_for(hash: Option<u64>, loaded: bool, on: bool) -> (u32, Option<bool>) {
    if hash == Some(LEAF_FAR_WIND.0) && loaded {
        (u32::from(on), Some(on))
    } else {
        (0, None)
    }
}

/// Live toggle word written to `ud[4].y` (dword 17, `Source::Zero`) for renewed trunk/leaf mesh shaders alone:
/// bit 0 = 1 when the part is active this turn, 0 when held off; bits 1..31 stay 0 so `XIAOHU_HOST_ZERO(ud[4].y >> 1u) == 0u`.
/// Never non-zero for a hash whose renewed build is not actually in place.
pub(super) fn foliage_mesh_wind_word(hash: Option<u64>) -> u32 {
    if hash == Some(LEAF_FAR_WIND.0) {
        let loaded = (LEAF_FAR_WIND_THERE[0].load(Relaxed) | LEAF_FAR_WIND_THERE[1].load(Relaxed)) != 0;
        let (word, hit) = leaf_far_wind_word_for(hash, loaded, LEAF_FAR_WIND_FAST.on());
        if let Some(on) = hit {
            LEAF_FAR_WIND_DRAWS[usize::from(!on)].fetch_add(1, Relaxed);
        }
        return word;
    }
    let loaded = TRUNK_FAR_WIND_THERE.each_ref().map(|c| (c[0].load(Relaxed) | c[1].load(Relaxed)) != 0);
    let (word, hit) = trunk_far_wind_word_for(hash, loaded, TRUNK_FAR_WIND_FAST.on());
    if let Some(on) = hit {
        TRUNK_FAR_WIND_DRAWS[usize::from(!on)].fetch_add(1, Relaxed);
    }
    word
}

fn mesh_match<'a>(enabled: bool, stage: Stage, code: &[u8], candidate: &'a [u8]) -> Option<&'a [u8]> {
    if !enabled || stage != Stage::Mesh || candidate.is_empty() {
        return None;
    }
    let there = declared(code)?;
    if declared(candidate).as_ref() != Some(&there) || (!traces(code) && traces(candidate)) {
        return None;
    }
    let old_out = super::values::handed_on(code).ok()?;
    let new_out = super::values::handed_on(candidate).ok()?;
    (!old_out.is_empty()
        && super::values::misfit(&new_out, &old_out, true).is_none()
        && super::values::misfit(&old_out, &new_out, true).is_none())
    .then_some(candidate)
}

fn mesh_table_for<'a>(table: &[(u64, [&'a [u8]; 2]); 2], enabled: bool, hash: u64, stage: Stage, form: u8, code: &[u8]) -> Option<(usize, usize, &'a [u8])> {
    let slot = match form {
        super::pack::OWN => 0,
        super::pack::OWN_PAIR => 1,
        _ => return None,
    };
    let idx = table.iter().position(|(h, _)| *h == hash)?;
    let forms = table[idx].1;
    // Require both whole and pair DXILs to be compiled so `ud[4].y` bit 0 never reaches an un-replaced sibling form.
    if forms[0].is_empty() || forms[1].is_empty() {
        return None;
    }
    mesh_match(enabled, stage, code, forms[slot]).map(|matched| (idx, slot, matched))
}

/// For the log: how many pipeline loads and draws took the far-wind trunk mesh shaders.
pub(super) fn trunk_far_wind_line() -> Option<String> {
    let loaded = TRUNK_FAR_WIND_THERE.each_ref().map(|c| c.each_ref().map(|n| n.load(Relaxed)));
    let draws = TRUNK_FAR_WIND_DRAWS.each_ref().map(|n| n.load(Relaxed));
    trunk_far_wind_said(loaded, draws)
}

fn trunk_far_wind_said(loaded: [[u32; 2]; 2], [on, off]: [u64; 2]) -> Option<String> {
    let total: u32 = loaded.iter().flatten().sum();
    (total > 0).then(|| {
        format!(
            "trunk far-wind fast path: 903776ba ({} whole, {} pair) and fe660f2d ({} whole, {} pair) loads; {on} draws on, {off} held off ({}, trunk_far_wind_fast)",
            loaded[0][0], loaded[0][1], loaded[1][0], loaded[1][1], TRUNK_FAR_WIND_FAST.switch
        )
    })
}

fn leaf_far_wind_for<'a>(forms: [&'a [u8]; 2], enabled: bool, hash: u64, stage: Stage, form: u8, code: &[u8]) -> Option<(usize, &'a [u8])> {
    let slot = match form {
        super::pack::OWN => 0,
        super::pack::OWN_PAIR => 1,
        _ => return None,
    };
    if hash != LEAF_FAR_WIND.0 || forms[0].is_empty() || forms[1].is_empty() {
        return None;
    }
    mesh_match(enabled, stage, code, forms[slot]).map(|matched| (slot, matched))
}

/// For the log: how many pipeline loads and draws took the far-wind skinned-leaf mesh shader.
pub(super) fn leaf_far_wind_line() -> Option<String> {
    let loaded = LEAF_FAR_WIND_THERE.each_ref().map(|n| n.load(Relaxed));
    let draws = LEAF_FAR_WIND_DRAWS.each_ref().map(|n| n.load(Relaxed));
    leaf_far_wind_said(loaded, draws)
}

fn leaf_far_wind_said([whole, pair]: [u32; 2], [on, off]: [u64; 2]) -> Option<String> {
    (whole + pair > 0).then(|| {
        format!(
            "leaf far-wind fast path: 89a62261 ({whole} whole, {pair} pair) loads; {on} draws on, {off} held off ({}, leaf_far_wind_fast)",
            LEAF_FAR_WIND_FAST.switch
        )
    })
}

/// Fast-path gate for `render/recorder.rs`: true once at least one renewed foliage/trunk pixel shader is in place.
#[inline]
pub(super) fn foliage_pixels_live() -> bool {
    FOLIAGE_PIXELS_LIVE.load(Relaxed)
}

fn foliage_pixel_word_for(hash: Option<u64>, leaf_loaded: [bool; 2], leaf_on: bool, trunk_loaded: [bool; 2], trunk_on: bool) -> (u32, Option<(bool, bool)>) {
    let Some(hash) = hash else { return (0, None) };
    if let Some(idx) = LEAF_PIXELS_EARLY.iter().position(|(h, _)| *h == hash) {
        if leaf_loaded[idx] {
            return (u32::from(leaf_on), Some((false, leaf_on)));
        }
        return (0, None);
    }
    if let Some(idx) = TRUNK_DRY_BINS.iter().position(|(h, _)| *h == hash) {
        if trunk_loaded[idx] {
            return (u32::from(trunk_on), Some((true, trunk_on)));
        }
        return (0, None);
    }
    (0, None)
}

/// Live toggle word written to `ud[4].y` (dword 17, `Source::Zero`) for renewed foliage/trunk pixel shaders alone:
/// bit 0 = 1 when the part is active this turn, 0 when held off; bits 1..31 stay 0 so `XIAOHU_HOST_ZERO(ud[4].y >> 1u) == 0u`.
/// Never non-zero for a hash whose renewed build is not actually in place.
pub(super) fn foliage_pixel_word(hash: Option<u64>) -> u32 {
    let leaf_loaded = LEAF_PIXELS_THERE.each_ref().map(|c| (c[0].load(Relaxed) | c[1].load(Relaxed)) != 0);
    let trunk_loaded = TRUNK_DRY_THERE.each_ref().map(|c| (c[0].load(Relaxed) | c[1].load(Relaxed)) != 0);
    let (word, hit) = foliage_pixel_word_for(hash, leaf_loaded, LEAF_PIXELS_FAST.on(), trunk_loaded, TRUNK_DRY_FAST.on());
    if let Some((is_trunk, on)) = hit {
        let slot = usize::from(!on);
        if is_trunk {
            TRUNK_DRY_DRAWS[slot].fetch_add(1, Relaxed);
        } else {
            LEAF_PIXELS_DRAWS[slot].fetch_add(1, Relaxed);
        }
    }
    word
}

fn pixel_match<'a>(enabled: bool, stage: Stage, code: &[u8], candidate: &'a [u8]) -> Option<&'a [u8]> {
    if !enabled || stage != Stage::Pixel || candidate.is_empty() {
        return None;
    }
    let there = declared(code)?;
    if declared(candidate).as_ref() != Some(&there) || (!traces(code) && traces(candidate)) {
        return None;
    }
    let old_in = super::values::taken(code).ok()?;
    let new_in = super::values::taken(candidate).ok()?;
    let old_out = super::values::handed_on(code).ok()?;
    let new_out = super::values::handed_on(candidate).ok()?;
    let in_ok = !old_in.is_empty()
        && super::values::misfit(&new_in, &old_in, true).is_none()
        && super::values::misfit(&old_in, &new_in, true).is_none();
    let out_ok = !old_out.is_empty()
        && super::values::misfit(&new_out, &old_out, false).is_none()
        && super::values::misfit(&old_out, &new_out, false).is_none();
    (in_ok && out_ok).then_some(candidate)
}

fn pixel_table_for<'a>(table: &[(u64, [&'a [u8]; 2]); 2], enabled: bool, hash: u64, stage: Stage, form: u8, code: &[u8]) -> Option<(usize, usize, &'a [u8])> {
    let slot = match form {
        super::pack::OWN => 0,
        super::pack::OWN_PAIR => 1,
        _ => return None,
    };
    let idx = table.iter().position(|(h, _)| *h == hash)?;
    let forms = table[idx].1;
    // Require both whole and pair DXILs to be compiled so `ud[4].y` bit 0 never reaches an un-replaced sibling form.
    if forms[0].is_empty() || forms[1].is_empty() {
        return None;
    }
    pixel_match(enabled, stage, code, forms[slot]).map(|matched| (idx, slot, matched))
}

/// For the log: how many pipeline loads and draws took the early-out leaf pixel shaders.
pub(super) fn leaf_pixels_line() -> Option<String> {
    let loaded = LEAF_PIXELS_THERE.each_ref().map(|c| c.each_ref().map(|n| n.load(Relaxed)));
    let draws = LEAF_PIXELS_DRAWS.each_ref().map(|n| n.load(Relaxed));
    leaf_pixels_said(loaded, draws)
}

fn leaf_pixels_said(loaded: [[u32; 2]; 2], [on, off]: [u64; 2]) -> Option<String> {
    let total: u32 = loaded.iter().flatten().sum();
    (total > 0).then(|| {
        format!(
            "leaf pixels early-out: 64ea0f34 ({} whole, {} pair) and 6539386a ({} whole, {} pair) loads; {on} draws on, {off} held off ({}, leaf_pixels_fast)",
            loaded[0][0], loaded[0][1], loaded[1][0], loaded[1][1], LEAF_PIXELS_FAST.switch
        )
    })
}

/// For the log: how many pipeline loads and draws took the dry-day trunk pixel shaders.
pub(super) fn trunk_dry_line() -> Option<String> {
    let loaded = TRUNK_DRY_THERE.each_ref().map(|c| c.each_ref().map(|n| n.load(Relaxed)));
    let draws = TRUNK_DRY_DRAWS.each_ref().map(|n| n.load(Relaxed));
    trunk_dry_said(loaded, draws)
}

fn trunk_dry_said(loaded: [[u32; 2]; 2], [on, off]: [u64; 2]) -> Option<String> {
    let total: u32 = loaded.iter().flatten().sum();
    (total > 0).then(|| {
        format!(
            "trunk dry-day fast path: 47ec4323 ({} whole, {} pair) and b0e293b1 ({} whole, {} pair) loads; {on} draws on, {off} held off ({}, trunk_dry_fast)",
            loaded[0][0], loaded[0][1], loaded[1][0], loaded[1][1], TRUNK_DRY_FAST.switch
        )
    })
}

/// The newer code for program `hash` in the pack's form `form`, where that is `code`.
pub(super) fn beside(hash: u64, stage: Stage, form: u8, code: &[u8]) -> Option<&'static [u8]> {
    if form == super::pack::OWN && READS.iter().any(|one| one.0 == hash) && wants_reads() {
        let new = among(&READS, hash, stage, code);
        if new.is_some() {
            READS_THERE.store(true, Relaxed);
        } else {
            tracing::warn!("PC renderer: {hash:016x}: nothing of ours with its reads together binds what the pack's does, or it was not made yet: the pack's runs (XIAOHU_NATIVE_CULL_READS, XIAOHU_NATIVE_SMALL_MESHLETS)");
        }
        return new;
    }
    if hash == SHORT_LEAVES_HASH && stage == Stage::Mesh && matches!(form, super::pack::OWN | super::pack::OWN_PAIR) && wants_short_leaves() {
        let slot = usize::from(form == super::pack::OWN_PAIR);
        let new = short_leaves_for(true, hash, stage, form, code);
        if new.is_some() {
            if SHORT_LEAVES_THERE[slot].fetch_add(1, Relaxed) == 0 {
                let kind = if slot == 0 { "whole" } else { "pair" };
                tracing::info!("PC renderer: {hash:016x}: 32-thread short-chain mesh shader in place for {kind} pipelines ({SHORT_LEAVES_SWITCH}=1)");
            }
        } else if !SHORT_LEAVES_WARNED[slot].swap(true, Relaxed) {
            let kind = if slot == 0 { "whole" } else { "pair" };
            tracing::warn!("PC renderer: {hash:016x}: short-chain {kind} mesh shader was not made yet or does not match the pack's bindings/outputs: the pack's runs ({SHORT_LEAVES_SWITCH}=1)");
        }
        return new;
    }
    if hash == LEAF_FAR_WIND.0 && stage == Stage::Mesh && matches!(form, super::pack::OWN | super::pack::OWN_PAIR) && wants_leaf_far_wind_fast() {
        let slot = usize::from(form == super::pack::OWN_PAIR);
        if let Some((_, new)) = leaf_far_wind_for(LEAF_FAR_WIND.1, true, hash, stage, form, code) {
            LEAF_FAR_WIND_LIVE.store(true, Relaxed);
            if LEAF_FAR_WIND_THERE[slot].fetch_add(1, Relaxed) == 0 {
                let kind = if slot == 0 { "whole" } else { "pair" };
                tracing::info!("PC renderer: {hash:016x}: bit-exact far-wind skinned-leaf mesh shader in place for {kind} pipelines ({}=1)", LEAF_FAR_WIND_FAST.switch);
            }
            return Some(new);
        }
        if !LEAF_FAR_WIND_WARNED[slot].swap(true, Relaxed) {
            let kind = if slot == 0 { "whole" } else { "pair" };
            tracing::warn!("PC renderer: {hash:016x}: far-wind {kind} skinned-leaf mesh shader was not made yet (`native/tools/leaf-far-wind-fast.ps1`) or does not match the pack's bindings/outputs: the pack's runs");
        }
        return None;
    }
    if stage == Stage::Mesh && matches!(form, super::pack::OWN | super::pack::OWN_PAIR)
        && let Some(idx) = TRUNK_FAR_WIND.iter().position(|(h, _)| *h == hash)
        && wants_trunk_far_wind_fast()
    {
        let slot = usize::from(form == super::pack::OWN_PAIR);
        if let Some((_, _, new)) = mesh_table_for(&TRUNK_FAR_WIND, true, hash, stage, form, code) {
            TRUNK_FAR_WIND_LIVE.store(true, Relaxed);
            if TRUNK_FAR_WIND_THERE[idx][slot].fetch_add(1, Relaxed) == 0 {
                let kind = if slot == 0 { "whole" } else { "pair" };
                tracing::info!("PC renderer: {hash:016x}: bit-exact far-wind trunk mesh shader in place for {kind} pipelines ({}=1)", TRUNK_FAR_WIND_FAST.switch);
            }
            return Some(new);
        }
        if !TRUNK_FAR_WIND_WARNED[idx][slot].swap(true, Relaxed) {
            let kind = if slot == 0 { "whole" } else { "pair" };
            tracing::warn!("PC renderer: {hash:016x}: far-wind {kind} trunk mesh shader was not made yet (`native/tools/trunk-far-wind-fast.ps1`) or does not match the pack's bindings/outputs: the pack's runs");
        }
        return None;
    }
    if stage == Stage::Pixel && matches!(form, super::pack::OWN | super::pack::OWN_PAIR) {
        let slot = usize::from(form == super::pack::OWN_PAIR);
        if let Some(idx) = LEAF_PIXELS_EARLY.iter().position(|(h, _)| *h == hash)
            && wants_leaf_pixels_fast()
        {
            if let Some((_, _, new)) = pixel_table_for(&LEAF_PIXELS_EARLY, true, hash, stage, form, code) {
                FOLIAGE_PIXELS_LIVE.store(true, Relaxed);
                if LEAF_PIXELS_THERE[idx][slot].fetch_add(1, Relaxed) == 0 {
                    let kind = if slot == 0 { "whole" } else { "pair" };
                    tracing::info!("PC renderer: {hash:016x}: bit-exact early-out leaf pixel shader in place for {kind} pipelines ({}=1)", LEAF_PIXELS_FAST.switch);
                }
                return Some(new);
            }
            if !LEAF_PIXELS_WARNED[idx][slot].swap(true, Relaxed) {
                let kind = if slot == 0 { "whole" } else { "pair" };
                tracing::warn!("PC renderer: {hash:016x}: early-out {kind} leaf pixel shader was not made yet (`native/tools/leaf-pixels-fast.ps1`) or does not match the pack's bindings/signatures: the pack's runs");
            }
            return None;
        }
        if let Some(idx) = TRUNK_DRY_BINS.iter().position(|(h, _)| *h == hash)
            && wants_trunk_dry_fast()
        {
            if let Some((_, _, new)) = pixel_table_for(&TRUNK_DRY_BINS, true, hash, stage, form, code) {
                FOLIAGE_PIXELS_LIVE.store(true, Relaxed);
                if TRUNK_DRY_THERE[idx][slot].fetch_add(1, Relaxed) == 0 {
                    let kind = if slot == 0 { "whole" } else { "pair" };
                    tracing::info!("PC renderer: {hash:016x}: bit-exact dry-day trunk pixel shader in place for {kind} pipelines ({}=1)", TRUNK_DRY_FAST.switch);
                }
                return Some(new);
            }
            if !TRUNK_DRY_WARNED[idx][slot].swap(true, Relaxed) {
                let kind = if slot == 0 { "whole" } else { "pair" };
                tracing::warn!("PC renderer: {hash:016x}: dry-day {kind} trunk pixel shader was not made yet (`native/tools/leaf-pixels-fast.ps1`) or does not match the pack's bindings/signatures: the pack's runs");
            }
            return None;
        }
    }
    None
}

/// The renderer's card is AMD's, and this is Wine.
static RADV: AtomicBool = AtomicBool::new(false);
/// The renderer's card, driver and switch (`XIAOHU_NATIVE_FAST_SUN_ALPHA=1`) allow [`SUN_ON_NVIDIA`].
static SUN: AtomicBool = AtomicBool::new(false);
/// The card and its driver allow programs of ours for the sun's tiles at all ([`sun_holds`]), whatever the switches say.
static SUN_HOLDS: AtomicBool = AtomicBool::new(false);

fn sun_asked() -> bool {
    xiaohu_native_core::switch::on(super::faster_rays::SUN) || super::faster_rays::asks(super::faster_rays::SUN)
}

/// Whether [`SUN_ON_NVIDIA`] runs in this process, once the card is known. Pipelines depend on it ([`super::prepare`]).
pub(super) fn sun_is_fast() -> bool {
    SUN.load(Relaxed)
}

/// Whether the card is NVIDIA's on Windows, with a driver that makes the sun's programs right, once the card is known. ([`super::sun_chequered`] goes by it.)
pub(super) fn sun_driver_is_right() -> bool {
    SUN_HOLDS.load(Relaxed)
}

/// Says what the renderer draws with: the maker of its card, its name, its driver's version as Windows counts it, and whether this is Wine. Before the
/// first program is asked for.
pub(super) fn drawn_with(vendor: u32, name: &str, driver: u64, wine: bool) {
    RADV.store(is_radv(vendor, wine), Relaxed);
    let holds = sun_holds(vendor, name, driver, wine);
    SUN_HOLDS.store(holds, Relaxed);
    let sun = sun_asked() && holds;
    SUN.store(sun, Relaxed);
    if is_radv(vendor, wine) {
        tracing::info!("PC renderer: an AMD card under Wine: the animation graphs' program is our own");
    }
    if sun {
        tracing::info!("PC renderer: sun shadows through coloured casters use the fast NVIDIA program (XIAOHU_NATIVE_FAST_SUN_ALPHA=1)");
    }
    match steady_mode() {
        SteadyMode::Standard => tracing::info!("PC renderer: steady indirect light temporal resolve is on ({STEADY_LIGHT_SWITCH}=1)"),
        SteadyMode::Leaves => tracing::info!("PC renderer: steady indirect light temporal resolve with steadier foliage is on ({STEADY_LEAVES_SWITCH}=1)"),
        SteadyMode::Off => {}
    }
    if vendor == AMD && radeon_lamp_waves_on() {
        tracing::info!("PC renderer: Radeon local-lamp shadow shader uses deterministic SV_GroupIndex wave IDs ({RADEON_LAMP_WAVES_SWITCH}=1)");
    }
}

fn is_radv(vendor: u32, wine: bool) -> bool {
    vendor == AMD && wine
}

/// NVIDIA's compiler of the drivers 616 to 620 makes this program wrong for Blackwell cards (left out there).
/// Under Wine another compiler makes it, and nobody has looked.
fn sun_holds(vendor: u32, name: &str, driver: u64, wine: bool) -> bool {
    // (32.0.16.2147 is NVIDIA's 621.47.)
    let (build, revision) = (driver >> 16 & 0xffff, driver & 0xffff);
    let wrong = driver == 0 || (61600..62100).contains(&(build % 10 * 10_000 + revision));
    vendor == NVIDIA && !wine && !(wrong && classify_adapter_description(name) == Arch::Blackwell)
}

fn word(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

/// A part of a program's container.
fn part<'a>(code: &'a [u8], name: &[u8; 4]) -> Option<&'a [u8]> {
    let parts = word(code, 28)?.min(64) as usize;
    let part = (0..parts).filter_map(|i| word(code, 32 + 4 * i)).map(|at| at as usize).find(|&at| code.get(at..at + 4) == Some(name))?;
    code.get(part + 8..part + 8 + word(code, part + 4)? as usize)
}

/// Whether a program wants a card that traces rays out of it (`D3D_SHADER_REQUIRES_RAYTRACING_TIER_1_1`). A pack for a card without has none.
fn traces(code: &[u8]) -> bool {
    part(code, b"SFI0").and_then(|wants| word(wants, 0)).is_some_and(|wants| wants & 0x10_0000 != 0)
}

/// Kind, space, first and last register of everything a program declares to bind (the `PSV0` part of its container), in order.
fn declared(code: &[u8]) -> Option<Vec<[u32; 4]>> {
    let data = part(code, b"PSV0")?;
    let list = 4 + word(data, 0)? as usize;
    let count = word(data, list)? as usize;
    if count == 0 {
        return Some(Vec::new());
    }
    let size = word(data, list + 4)? as usize;
    let mut all = (0..count)
        .map(|n| {
            let at = list + 8 + n * size;
            Some([word(data, at)?, word(data, at + 4)?, word(data, at + 8)?, word(data, at + 12)?])
        })
        .collect::<Option<Vec<_>>>()?;
    all.sort_unstable();
    Some(all)
}

/// The masks of materials: in a pack for AMD's cards that one is the translation and stays it (`xiaohu-native-pack`, `ours.rs`, `PROVED_ON_NVIDIA`).
const NOT_ON_AMDS: u64 = 0xf0c9_1b4d_2578_f5bf;

/// The newer code for program `hash`, of which a pack has `code`.
pub(super) fn of(hash: u64, stage: Stage, code: &[u8]) -> Option<&'static [u8]> {
    let is_radeon = super::card::radeon().is_some();
    if let Some(fixed) = radeon_lamp_waves_for(radeon_lamp_waves_on(), is_radeon, hash, stage, code) {
        return Some(fixed);
    }
    if (hash == NOT_ON_AMDS || OWN_ON_RADEON.contains(&hash)) && is_radeon {
        return None;
    }
    let normals = super::rays::wants_normals() && super::card::radeon().is_none();
    normals
        .then(|| among(&NORMALS, hash, stage, code))
        .flatten()
        .or_else(|| steady_for(steady_mode(), hash, stage, code))
        .or_else(|| on([RADV.load(Relaxed), SUN.load(Relaxed)], hash, stage, code))
}

/// `apart`: whether [`ROUNDS_ON_RADV`] and [`SUN_ON_NVIDIA`] run.
fn on(apart: [bool; 2], hash: u64, stage: Stage, code: &[u8]) -> Option<&'static [u8]> {
    let apart = [&ROUNDS_ON_RADV, &SUN_ON_NVIDIA].into_iter().zip(apart).filter_map(|(one, runs)| runs.then_some(one));
    among(RENEWED.iter().chain(apart), hash, stage, code)
}

fn among(all: impl IntoIterator<Item = &'static (u64, &'static [&'static [u8]])>, hash: u64, stage: Stage, code: &[u8]) -> Option<&'static [u8]> {
    if stage != Stage::Compute {
        return None;
    }
    let forms = all.into_iter().find(|r| r.0 == hash)?.1;
    let there = declared(code)?;
    forms.iter().copied().find(|new| declared(new).as_ref() == Some(&there) && (traces(code) || !traces(new)))
}

#[cfg(test)]
mod bilateral_grid;
#[cfg(test)]
mod chequered;
#[cfg(test)]
mod cull_reads;
#[cfg(test)]
mod leaves;
#[cfg(test)]
mod nearby;
#[cfg(test)]
mod rounds;
#[cfg(test)]
mod shader_bins;
#[cfg(test)]
mod skin;
#[cfg(test)]
mod sun;
#[cfg(test)]
mod tiles;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_newer_program_takes_the_place_of_one_that_binds_the_same() {
        for (hash, forms) in RENEWED {
            for (n, form) in forms.iter().enumerate() {
                assert!(form.starts_with(b"DXBC") && u32::from_le_bytes(form[24..28].try_into().unwrap()) as usize == form.len(), "{hash:016x}");
                assert!(!declared(form).unwrap().is_empty());
                // Each form for its own kind of pack, whatever else is in the code there.
                assert_eq!(of(hash, Stage::Compute, form).unwrap().as_ptr(), forms[n].as_ptr(), "{hash:016x}");
            }
            assert!(of(hash, Stage::Pixel, forms[0]).is_none());
        }
    }

    #[test]
    fn the_masks_of_materials_stay_the_packs_on_amds_cards() {
        use crate::render::card::{Radeon, TEST_RADEON};
        let renewed = || RENEWED.iter().filter(|r| of(r.0, Stage::Compute, r.1[0]).is_some()).map(|r| r.0).collect::<Vec<_>>();
        let was = TEST_RADEON.replace(Some(Radeon::Rdna3));
        let on_amds = renewed();
        TEST_RADEON.set(was);
        assert_eq!((on_amds, renewed().len()), (vec![0x0e90_505e_ff27_4aa4, 0xb1eb_5db3_61c1_0621, 0xc078_2359_1d4c_66c0], RENEWED.len()));
    }

    /// The shadows of local lights trace. In a pack for a card without rays that program does not, and stays, though it may bind the same.
    #[test]
    fn a_program_that_traces_takes_no_place_of_one_that_does_not() {
        let tracing: Vec<_> = RENEWED.iter().filter(|(_, forms)| traces(forms[0])).collect();
        assert_eq!(tracing.len(), 5);
        for (hash, forms) in tracing {
            let mut without = forms[0].to_vec();
            let wants = part(&without, b"SFI0").unwrap().as_ptr() as usize - without.as_ptr() as usize;
            without[wants + 2] &= !0x10;
            assert!(!traces(&without) && declared(&without) == declared(forms[0]));
            assert!(of(*hash, Stage::Compute, &without).is_none() && of(*hash, Stage::Compute, forms[0]).is_some(), "{hash:016x}");
        }
    }

    #[test]
    fn the_graphs_program_is_ours_on_an_amd_card_under_wine_alone() {
        let (hash, forms) = ROUNDS_ON_RADV;
        for (vendor, wine, ours) in [(AMD, true, true), (AMD, false, false), (0x10de, true, false), (0x10de, false, false), (0x8086, true, false), (0, true, false)] {
            assert_eq!(is_radv(vendor, wine), ours, "{vendor:#x} {wine}");
            let new = on([is_radv(vendor, wine), false], hash, Stage::Compute, forms[0]);
            assert_eq!(new.map(<[u8]>::as_ptr), ours.then_some(forms[0].as_ptr()), "{vendor:#x} {wine}");
            // The others do not ask for the card.
            assert!(RENEWED.iter().all(|(hash, forms)| on([is_radv(vendor, wine), false], *hash, Stage::Compute, forms[0]).is_some()));
        }
        // Nobody has said which card it is (and none of these tests does): the pack's.
        assert!(of(hash, Stage::Compute, forms[0]).is_none());
        // Not where the pack's binds anything else, and not in another stage.
        assert!(on([true; 2], hash, Stage::Compute, RENEWED[0].1[0]).is_none() && on([true; 2], hash, Stage::Pixel, forms[0]).is_none());
    }

    /// What the converter's own binds in a pack for any card: the words, the constants of its table at a register, the tables' lists.
    #[test]
    fn the_graphs_program_binds_what_the_packs_does() {
        assert_eq!(declared(ROUNDS_ON_RADV.1[0]).unwrap(), [[2, 0, 0, 0], [2, 1, 128, 128], [4, 1, 252, 252]]);
    }

    /// On NVIDIA's Blackwell cards the drivers 616 to 620 are said to make it wrong: there, and wherever nobody has seen it, the pack's runs.
    #[test]
    fn the_suns_program_is_ours_on_nvidias_cards_with_a_driver_that_makes_it_right() {
        let of = |n: u64| 32 << 48 | (10 + n / 10_000) << 16 | n % 10_000;
        for (vendor, name, driver, wine, ours) in [
            (NVIDIA, "NVIDIA GeForce RTX 3060 Ti", of(62147), false, true),
            (NVIDIA, "NVIDIA GeForce RTX 3060 Ti", of(61742), false, true),
            (NVIDIA, "NVIDIA GeForce RTX 4070 Ti", of(61742), false, true),
            (NVIDIA, "NVIDIA RTX 5000 Ada Generation", of(61742), false, true),
            (NVIDIA, "NVIDIA GeForce RTX 5070", of(61599), false, true),
            (NVIDIA, "NVIDIA GeForce RTX 5070", of(61600), false, false),
            (NVIDIA, "NVIDIA GeForce RTX 5090 Laptop GPU", of(61742), false, false),
            (NVIDIA, "NVIDIA RTX PRO 6000 Blackwell Workstation Edition", of(62099), false, false),
            (NVIDIA, "NVIDIA GeForce RTX 5070", of(62100), false, true),
            (NVIDIA, "NVIDIA GeForce RTX 5070", 0, false, false),
            (NVIDIA, "NVIDIA GeForce RTX 3060 Ti", of(62147), true, false),
            (AMD, "AMD Radeon RX 9070 XT", of(62147), false, false),
            (0x8086, "Intel(R) Arc(TM) B580 Graphics", of(62147), false, false),
        ] {
            assert_eq!(sun_holds(vendor, name, driver, wine), ours, "{name} {driver:#x} {wine}");
        }
        let (hash, forms) = SUN_ON_NVIDIA;
        assert_eq!(on([false, true], hash, Stage::Compute, forms[0]).map(<[u8]>::as_ptr), Some(forms[0].as_ptr()));
        assert!(on([true, false], hash, Stage::Compute, forms[0]).is_none());
        // Nobody has said which card it is (and the switch is off by default): the pack's.
        assert!(super::of(hash, Stage::Compute, forms[0]).is_none());
    }

    /// Those that find normals look into the pool, trace, and run for nobody who does not ask.
    #[test]
    fn the_programs_that_find_normals_run_by_a_switch_alone() {
        for (hash, forms) in NORMALS {
            assert!(forms.len() == 1 && forms[0].starts_with(b"DXBC") && traces(forms[0]), "{hash:016x}");
            let binds = declared(forms[0]).unwrap();
            for place in [248, 254] {
                assert!(binds.iter().any(|b| b[0] >= 6 && b[1..] == [1, place, place]), "{hash:016x}: {binds:?}");
            }
            assert_eq!(among(&NORMALS, hash, Stage::Compute, forms[0]).unwrap().as_ptr(), forms[0].as_ptr());
            assert!(among(&NORMALS, hash, Stage::Pixel, forms[0]).is_none());
            assert!(RENEWED.iter().all(|r| r.0 != hash) && on([true, false], hash, Stage::Compute, forms[0]).is_none());
            assert_eq!(of(hash, Stage::Compute, forms[0]).is_some(), crate::render::rays::wants_normals(), "{hash:016x}");
        }
    }

    /// Each finds its place in this PC's pack, which is what [`finds_normals`] asks for with the switch on.
    #[test]
    #[ignore = "needs the pack of the game's programs, one that is not for a Radeon"]
    fn the_programs_that_find_normals_bind_what_the_real_packs_do() {
        let pack = super::super::pack::Pack::open(&super::super::pack::tests::real()).unwrap();
        for (hash, forms) in NORMALS {
            let there = pack.program(hash, Stage::Compute).unwrap();
            assert_eq!(declared(&there.code), declared(forms[0]), "{hash:016x}");
        }
    }

    /// Nobody has them who does not ask, and they stand for the form with the closer test alone.
    #[test]
    fn the_culling_with_its_reads_together_has_to_be_asked_for() {
        use crate::render::pack::{OWN, WIDE};
        for (hash, forms) in READS {
            assert!(!forms[0].is_empty(), "{hash:016x}: not made yet (`native/tools/cull-reads.ps1`)");
            assert!(forms[0].starts_with(b"DXBC") && u32::from_le_bytes(forms[0][24..28].try_into().unwrap()) as usize == forms[0].len(), "{hash:016x}");
            assert_eq!(among(&READS, hash, Stage::Compute, forms[0]).unwrap().as_ptr(), forms[0].as_ptr());
            // The pack's usual one is the title's, which binds otherwise, and no other list has them.
            assert!(of(hash, Stage::Compute, forms[0]).is_none() && RENEWED.iter().all(|r| r.0 != hash));
            if ["XIAOHU_NATIVE_CULL_READS", "XIAOHU_NATIVE_SMALL_MESHLETS", "XIAOHU_NATIVE_PC_PARTS"].iter().all(|name| std::env::var_os(name).is_none()) {
                assert!([OWN, WIDE].iter().all(|form| beside(hash, Stage::Compute, *form, forms[0]).is_none()));
            }
        }
        assert_eq!(declared(READS[0].1[0]), declared(READS[1].1[0]));
        assert!(among(&READS, READS[0].0, Stage::Compute, b"").is_none());
    }

    /// They find their places in this PC's pack.
    #[test]
    #[ignore = "needs the pack of the game's programs, one for an NVIDIA card"]
    fn the_culling_with_its_reads_together_binds_what_the_real_packs_does() {
        use crate::render::pack::OWN;
        let pack = super::super::pack::Pack::open(&super::super::pack::tests::real()).unwrap();
        for (hash, forms) in READS {
            let there = pack.beside(hash, Stage::Compute, OWN).unwrap().unwrap();
            assert_eq!(declared(&there.code), declared(forms[0]), "{hash:016x}");
        }
    }

    #[test]
    fn one_that_binds_anything_else_stays() {
        let (hash, forms) = RENEWED[0];
        let mut other = forms[0].to_vec();
        let part = other.windows(4).position(|w| w == b"PSV0").unwrap() + 8;
        let list = part + 4 + u32::from_le_bytes(other[part..part + 4].try_into().unwrap()) as usize;
        other[list + 8 + 8] ^= 1;
        assert!(of(hash, Stage::Compute, &other).is_none());
        assert!(of(hash, Stage::Compute, b"no container").is_none());
        assert!(of(hash ^ 1, Stage::Compute, forms[0]).is_none());
        for n in 0..forms[0].len().min(4096) {
            let _ = declared(&forms[0][..n]);
        }
    }

    /// The pack of this PC has every one of them in a form there is a newer one for.
    #[test]
    #[ignore = "needs the pack of the game's programs"]
    fn every_one_has_its_place_in_the_real_pack() {
        let pack = super::super::pack::Pack::open(&super::super::pack::tests::real()).unwrap();
        for (hash, forms) in RENEWED {
            let program = pack.program(hash, Stage::Compute).unwrap();
            assert!(forms.iter().any(|f| **f == program.code[..]), "{hash:016x}");
        }
    }

    #[test]
    fn steady_indirect_light_defaults_off_and_matches_tabled_bindings() {
        let [std_dxil, leaves_dxil] = [STEADY_LIGHT.1[0], STEADY_LIGHT_LEAVES.1[0]];
        for dxil in [std_dxil, leaves_dxil] {
            assert!(dxil.starts_with(b"DXBC") && u32::from_le_bytes(dxil[24..28].try_into().unwrap()) as usize == dxil.len());
            assert!(!declared(dxil).unwrap().is_empty());
        }
        assert_eq!(declared(std_dxil), declared(leaves_dxil));
        assert_eq!(steady_mode_from(None, None, false, false), SteadyMode::Off);
        assert_eq!(steady_mode_from(Some("0"), Some("off"), false, false), SteadyMode::Off);
        assert_eq!(steady_mode_from(Some("1"), None, false, false), SteadyMode::Standard);
        assert_eq!(steady_mode_from(None, Some("1"), false, false), SteadyMode::Leaves);
        assert_eq!(steady_mode_from(Some("1"), Some("1"), false, false), SteadyMode::Leaves);
        assert_eq!(steady_mode_from(Some("1"), None, true, false), SteadyMode::Off);
        assert_eq!(steady_mode_from(Some("1"), None, false, true), SteadyMode::Off);
        let hash = STEADY_LIGHT.0;
        assert!(steady_for(SteadyMode::Off, hash, Stage::Compute, std_dxil).is_none());
        assert_eq!(steady_for(SteadyMode::Standard, hash, Stage::Compute, std_dxil).map(<[u8]>::as_ptr), Some(std_dxil.as_ptr()));
        assert_eq!(steady_for(SteadyMode::Leaves, hash, Stage::Compute, std_dxil).map(<[u8]>::as_ptr), Some(leaves_dxil.as_ptr()));
        assert!(steady_for(SteadyMode::Standard, hash, Stage::Pixel, std_dxil).is_none());
        assert!(of(hash, Stage::Compute, std_dxil).is_none(), "off by default until opted in");
    }

    #[test]
    fn radeon_lamp_waves_defaults_off_and_replaces_only_on_radeon_when_opted_in() {
        let (hash, forms) = RADEON_LAMP_WAVES;
        let dxil = forms[0];
        assert!(dxil.starts_with(b"DXBC") && u32::from_le_bytes(dxil[24..28].try_into().unwrap()) as usize == dxil.len());
        assert!(traces(dxil));
        let base_dxil = RENEWED.iter().find(|r| r.0 == hash).unwrap().1[0];
        assert_eq!(declared(dxil), declared(base_dxil));
        for off in [None, Some(""), Some("0"), Some("off"), Some("false"), Some("no")] {
            assert!(!radeon_lamp_waves_from(off), "{off:?}");
        }
        for on in [Some("1"), Some("on"), Some(" ON "), Some("true"), Some("yes")] {
            assert!(radeon_lamp_waves_from(on), "{on:?}");
        }
        assert!(radeon_lamp_waves_for(false, true, hash, Stage::Compute, dxil).is_none());
        assert!(radeon_lamp_waves_for(true, false, hash, Stage::Compute, dxil).is_none());
        assert!(radeon_lamp_waves_for(true, true, hash, Stage::Pixel, dxil).is_none());
        assert_eq!(radeon_lamp_waves_for(true, true, hash, Stage::Compute, dxil).map(<[u8]>::as_ptr), Some(dxil.as_ptr()));
        // Must not replace a non-tracing pack entry.
        let mut without = dxil.to_vec();
        let wants = part(&without, b"SFI0").unwrap().as_ptr() as usize - without.as_ptr() as usize;
        without[wants + 2] &= !0x10;
        assert!(radeon_lamp_waves_for(true, true, hash, Stage::Compute, &without).is_none());
    }

    #[test]
    fn short_leaves_replaces_only_89a62261_mesh_when_enabled_and_matching() {
        use super::super::pack::{ASKS, OWN, OWN_PAIR, WIDE};
        use super::super::values::tests::{container, value};
        let mesh_dxbc = |bindings: &[[u32; 4]], outputs: &[super::super::values::Value]| -> Vec<u8> {
            let osg_box = container(b"OSG1", outputs);
            let osg_body = part(&osg_box, b"OSG1").unwrap();
            let mut psv_body: Vec<u8> = [0u32, bindings.len() as u32, 16].into_iter().flat_map(u32::to_le_bytes).collect();
            for &b in bindings {
                psv_body.extend(b.into_iter().flat_map(u32::to_le_bytes));
            }
            let psv_at = 40u32;
            let osg_at = psv_at + 8 + psv_body.len() as u32;
            let total = osg_at + 8 + osg_body.len() as u32;
            let mut out = b"DXBC".to_vec();
            out.extend([0u8; 20]);
            out.extend([total, 2, psv_at, osg_at].into_iter().flat_map(u32::to_le_bytes));
            out.extend(b"PSV0");
            out.extend((psv_body.len() as u32).to_le_bytes());
            out.extend(psv_body);
            out.extend(b"OSG1");
            out.extend((osg_body.len() as u32).to_le_bytes());
            out.extend(osg_body);
            out
        };
        for off in [None, Some(""), Some("0"), Some("off"), Some("false"), Some("no")] {
            assert!(!short_leaves_from(off), "{off:?}");
        }
        for on in [Some("1"), Some("on"), Some(" ON "), Some("true"), Some("yes")] {
            assert!(short_leaves_from(on), "{on:?}");
        }
        assert_eq!([true, false].map(|by| short_leaves_wanted(None, || by)), [true, false]);
        assert_eq!([true, false].map(|by| short_leaves_wanted(Some(" "), || by)), [true, false]);
        assert!(!short_leaves_wanted(Some("0"), || unreachable!()));
        assert!(short_leaves_wanted(Some("1"), || unreachable!()));
        let binds = [[0, 0, 0, 0], [2, 1, 252, 252], [2, 1, 253, 253], [2, 1, 3, 3], [1, 0, 0, 0]];
        let other_binds = [[0, 0, 0, 0], [2, 4, 0, 0]];
        let whole_out = [value("sv_position", 0, 0, 0xf), value("texcoord", 0, 1, 0xf), value("texcoord", 11, 3, 0x7)];
        let pair_out = [value("sv_position", 0, 0, 0xf), value("texcoord", 0, 1, 0xf), value("texcoord", 12, 2, 0x8)];
        let old_whole = mesh_dxbc(&binds, &whole_out);
        let new_whole = mesh_dxbc(&binds, &whole_out);
        let old_pair = mesh_dxbc(&binds, &pair_out);
        let wide_whole = mesh_dxbc(&other_binds, &whole_out);
        // Matching bindings and outputs replace when enabled.
        assert_eq!(short_leaves_match(true, SHORT_LEAVES_HASH, Stage::Mesh, &old_whole, &new_whole).map(<[u8]>::as_ptr), Some(new_whole.as_ptr()));
        // Off by default, wrong hash, wrong stage, empty candidate, binding mismatch, or output mismatch all decline.
        assert!(short_leaves_match(false, SHORT_LEAVES_HASH, Stage::Mesh, &old_whole, &new_whole).is_none());
        assert!(short_leaves_match(true, SHORT_LEAVES_HASH ^ 1, Stage::Mesh, &old_whole, &new_whole).is_none());
        assert!(short_leaves_match(true, SHORT_LEAVES_HASH, Stage::Compute, &old_whole, &new_whole).is_none());
        assert!(short_leaves_match(true, SHORT_LEAVES_HASH, Stage::Mesh, &old_whole, b"").is_none());
        assert!(short_leaves_match(true, SHORT_LEAVES_HASH, Stage::Mesh, &wide_whole, &new_whole).is_none());
        assert!(short_leaves_match(true, SHORT_LEAVES_HASH, Stage::Mesh, &old_pair, &new_whole).is_none());
        // `short_leaves_for` rejects forms other than OWN and OWN_PAIR (such as WIDE or OWN + ASKS).
        assert!(short_leaves_for(true, SHORT_LEAVES_HASH, Stage::Mesh, WIDE, &old_whole).is_none());
        assert!(short_leaves_for(true, SHORT_LEAVES_HASH, Stage::Mesh, OWN + ASKS, &old_whole).is_none());
        // When compiled blobs are present, they must be valid DXBC containers with bindings and outputs.
        for (form, blob) in [(OWN, SHORT_LEAVES_WHOLE), (OWN_PAIR, SHORT_LEAVES_PAIR)] {
            if !blob.is_empty() {
                assert!(blob.starts_with(b"DXBC") && u32::from_le_bytes(blob[24..28].try_into().unwrap()) as usize == blob.len(), "form {form}");
                assert!(!declared(blob).unwrap().is_empty(), "form {form}");
                assert!(!super::super::values::handed_on(blob).unwrap().is_empty(), "form {form}");
                assert_eq!(short_leaves_for(true, SHORT_LEAVES_HASH, Stage::Mesh, form, blob).map(<[u8]>::as_ptr), Some(blob.as_ptr()));
            }
        }
        // Off by default through `beside` when env var is unset.
        if std::env::var_os(SHORT_LEAVES_SWITCH).is_none() {
            assert!(beside(SHORT_LEAVES_HASH, Stage::Mesh, OWN, &old_whole).is_none());
            assert!(beside(SHORT_LEAVES_HASH, Stage::Mesh, OWN_PAIR, &old_pair).is_none());
        }
        assert_eq!(short_leaves_said([0, 0]), None);
        let line = short_leaves_said([2, 5]).unwrap();
        assert!(line.contains("89a622617919c92a") && line.contains("2 whole and 5 pair") && line.contains(SHORT_LEAVES_SWITCH), "{line}");
    }

    /// Both short-chain builds fit this PC's NVIDIA pack (`native/tools/short-leaves.ps1` makes them first).
    #[test]
    #[ignore = "needs the pack of the game's programs (NVIDIA) and compiled short-leaves DXILs"]
    fn short_leaves_matches_the_real_pack() {
        use super::super::pack::{OWN, OWN_PAIR};
        let pack = super::super::pack::Pack::open(&super::super::pack::tests::real()).unwrap();
        let whole = pack.beside(SHORT_LEAVES_HASH, Stage::Mesh, OWN).unwrap().unwrap();
        let pair = pack.code_beside(SHORT_LEAVES_HASH, Stage::Mesh, OWN_PAIR).unwrap();
        assert!(!SHORT_LEAVES_WHOLE.is_empty() && !SHORT_LEAVES_PAIR.is_empty(), "run native/tools/short-leaves.ps1 first");
        assert!(short_leaves_for(true, SHORT_LEAVES_HASH, Stage::Mesh, OWN, &whole.code).is_some());
        assert!(short_leaves_for(true, SHORT_LEAVES_HASH, Stage::Mesh, OWN_PAIR, &pair).is_some());
    }

    #[test]
    fn leaf_pixels_fast_and_trunk_dry_fast_match_only_own_and_pair_pixel_forms() {
        use super::super::pack::{ASKS, OWN, OWN_PAIR, WIDE};
        use super::super::values::tests::{container, value};
        let pixel_dxbc = |bindings: &[[u32; 4]], inputs: &[super::super::values::Value], outputs: &[super::super::values::Value]| -> Vec<u8> {
            let isg_box = container(b"ISG1", inputs);
            let isg_body = part(&isg_box, b"ISG1").unwrap();
            let osg_box = container(b"OSG1", outputs);
            let osg_body = part(&osg_box, b"OSG1").unwrap();
            let mut psv_body: Vec<u8> = [0u32, bindings.len() as u32, 16].into_iter().flat_map(u32::to_le_bytes).collect();
            for &b in bindings {
                psv_body.extend(b.into_iter().flat_map(u32::to_le_bytes));
            }
            let psv_at = 44u32;
            let isg_at = psv_at + 8 + psv_body.len() as u32;
            let osg_at = isg_at + 8 + isg_body.len() as u32;
            let total = osg_at + 8 + osg_body.len() as u32;
            let mut out = b"DXBC".to_vec();
            out.extend([0u8; 20]);
            out.extend([total, 3, psv_at, isg_at, osg_at].into_iter().flat_map(u32::to_le_bytes));
            out.extend(b"PSV0");
            out.extend((psv_body.len() as u32).to_le_bytes());
            out.extend(psv_body);
            out.extend(b"ISG1");
            out.extend((isg_body.len() as u32).to_le_bytes());
            out.extend(isg_body);
            out.extend(b"OSG1");
            out.extend((osg_body.len() as u32).to_le_bytes());
            out.extend(osg_body);
            out
        };
        let binds = [[0, 0, 0, 0], [2, 1, 252, 252], [2, 1, 253, 253]];
        let other_binds = [[0, 0, 0, 0], [2, 4, 0, 0]];
        let whole_in = [value("sv_position", 0, 0, 0xf), value("texcoord", 0, 1, 0xf), value("texcoord", 11, 3, 0x7)];
        let pair_in = [value("sv_position", 0, 0, 0xf), value("texcoord", 0, 1, 0xf), value("texcoord", 12, 2, 0x8)];
        let leaf_out = [value("sv_target", 0, 0, 0xf), value("sv_target", 1, 1, 0x7), value("sv_target", 2, 2, 0x3)];
        let trunk_out = [value("sv_target", 0, 0, 0xf), value("sv_target", 1, 1, 0xf), value("sv_target", 2, 2, 0xf), value("sv_target", 3, 3, 0xf), value("sv_target", 4, 4, 0x3)];
        let old_whole = pixel_dxbc(&binds, &whole_in, &leaf_out);
        let new_whole = pixel_dxbc(&binds, &whole_in, &leaf_out);
        let old_pair = pixel_dxbc(&binds, &pair_in, &leaf_out);
        let new_pair = pixel_dxbc(&binds, &pair_in, &leaf_out);
        let wide_whole = pixel_dxbc(&other_binds, &whole_in, &leaf_out);
        let wrong_out = pixel_dxbc(&binds, &whole_in, &trunk_out);

        assert_eq!(pixel_match(true, Stage::Pixel, &old_whole, &new_whole).map(<[u8]>::as_ptr), Some(new_whole.as_ptr()));
        assert!(pixel_match(false, Stage::Pixel, &old_whole, &new_whole).is_none());
        assert!(pixel_match(true, Stage::Mesh, &old_whole, &new_whole).is_none());
        assert!(pixel_match(true, Stage::Pixel, &old_whole, b"").is_none());
        assert!(pixel_match(true, Stage::Pixel, &wide_whole, &new_whole).is_none());
        assert!(pixel_match(true, Stage::Pixel, &old_pair, &new_whole).is_none());
        assert!(pixel_match(true, Stage::Pixel, &old_whole, &wrong_out).is_none());

        // Table lookup requires both whole and pair blobs non-empty, and rejects WIDE or OWN + ASKS.
        let full_table: [(u64, [&[u8]; 2]); 2] = [
            (LEAF_PIXELS_EARLY[0].0, [&new_whole, &new_pair]),
            (LEAF_PIXELS_EARLY[1].0, [&new_whole, b""]),
        ];
        assert!(pixel_table_for(&full_table, true, LEAF_PIXELS_EARLY[0].0, Stage::Pixel, OWN, &old_whole).is_some());
        assert!(pixel_table_for(&full_table, true, LEAF_PIXELS_EARLY[0].0, Stage::Pixel, OWN_PAIR, &old_pair).is_some());
        assert!(pixel_table_for(&full_table, true, LEAF_PIXELS_EARLY[0].0, Stage::Pixel, WIDE, &old_whole).is_none());
        assert!(pixel_table_for(&full_table, true, LEAF_PIXELS_EARLY[0].0, Stage::Pixel, OWN + ASKS, &old_whole).is_none());
        // Half-compiled hash (pair empty) declines both whole and pair so `ud[4].y` bit 0 never reaches an un-replaced sibling.
        assert!(pixel_table_for(&full_table, true, LEAF_PIXELS_EARLY[1].0, Stage::Pixel, OWN, &old_whole).is_none());

        // Live toggle word: bit 0 only for loaded hashes while their part is on; bits 1..31 always 0.
        let (h_leaf0, h_leaf1) = (LEAF_PIXELS_EARLY[0].0, LEAF_PIXELS_EARLY[1].0);
        let (h_trunk0, h_trunk1) = (TRUNK_DRY_BINS[0].0, TRUNK_DRY_BINS[1].0);
        assert_eq!(foliage_pixel_word_for(Some(h_leaf0), [true, false], true, [false, false], false), (1, Some((false, true))));
        assert_eq!(foliage_pixel_word_for(Some(h_leaf0), [true, false], false, [false, false], false), (0, Some((false, false))));
        assert_eq!(foliage_pixel_word_for(Some(h_leaf1), [true, false], true, [false, false], false), (0, None));
        assert_eq!(foliage_pixel_word_for(Some(h_trunk0), [false, false], false, [true, false], true), (1, Some((true, true))));
        assert_eq!(foliage_pixel_word_for(Some(h_trunk1), [false, false], false, [true, false], true), (0, None));
        assert_eq!(foliage_pixel_word_for(Some(0x1234), [true, true], true, [true, true], true), (0, None));
        assert_eq!(foliage_pixel_word_for(None, [true, true], true, [true, true], true), (0, None));

        // Off by default through `beside` when env vars are unset.
        if [LEAF_PIXELS_FAST.switch, TRUNK_DRY_FAST.switch, "XIAOHU_NATIVE_PC_PARTS"].iter().all(|k| std::env::var_os(k).is_none()) {
            for hash in [h_leaf0, h_leaf1, h_trunk0, h_trunk1] {
                assert!(beside(hash, Stage::Pixel, OWN, &old_whole).is_none());
                assert!(beside(hash, Stage::Pixel, OWN_PAIR, &old_pair).is_none());
            }
        }

        // Log line formatting.
        assert_eq!(leaf_pixels_said([[0; 2]; 2], [0, 0]), None);
        let leaf_line = leaf_pixels_said([[1, 2], [3, 4]], [100, 50]).unwrap();
        assert!(leaf_line.contains("64ea0f34 (1 whole, 2 pair)") && leaf_line.contains("6539386a (3 whole, 4 pair)") && leaf_line.contains("100 draws on, 50 held off"), "{leaf_line}");
        assert_eq!(trunk_dry_said([[0; 2]; 2], [0, 0]), None);
        let trunk_line = trunk_dry_said([[2, 3], [4, 5]], [70, 30]).unwrap();
        assert!(trunk_line.contains("47ec4323 (2 whole, 3 pair)") && trunk_line.contains("b0e293b1 (4 whole, 5 pair)") && trunk_line.contains("70 draws on, 30 held off"), "{trunk_line}");
    }

    #[test]
    fn trunk_far_wind_fast_matches_only_own_and_pair_mesh_forms() {
        use super::super::pack::{ASKS, OWN, OWN_PAIR, WIDE};
        use super::super::values::tests::{container, value};
        let mesh_dxbc = |bindings: &[[u32; 4]], outputs: &[super::super::values::Value]| -> Vec<u8> {
            let osg_box = container(b"OSG1", outputs);
            let osg_body = part(&osg_box, b"OSG1").unwrap();
            let mut psv_body: Vec<u8> = [0u32, bindings.len() as u32, 16].into_iter().flat_map(u32::to_le_bytes).collect();
            for &b in bindings {
                psv_body.extend(b.into_iter().flat_map(u32::to_le_bytes));
            }
            let psv_at = 40u32;
            let osg_at = psv_at + 8 + psv_body.len() as u32;
            let total = osg_at + 8 + osg_body.len() as u32;
            let mut out = b"DXBC".to_vec();
            out.extend([0u8; 20]);
            out.extend([total, 2, psv_at, osg_at].into_iter().flat_map(u32::to_le_bytes));
            out.extend(b"PSV0");
            out.extend((psv_body.len() as u32).to_le_bytes());
            out.extend(psv_body);
            out.extend(b"OSG1");
            out.extend((osg_body.len() as u32).to_le_bytes());
            out.extend(osg_body);
            out
        };
        let binds = [[0, 0, 0, 0], [2, 1, 252, 252], [2, 1, 253, 253], [2, 1, 3, 3], [1, 0, 0, 0]];
        let other_binds = [[0, 0, 0, 0], [2, 4, 0, 0]];
        let whole_out = [value("sv_position", 0, 0, 0xf), value("color", 1, 1, 0xf), value("texcoord", 17, 8, 0xf)];
        let pair_out = [value("sv_position", 0, 0, 0xf), value("texcoord", 0, 1, 0xf), value("texcoord", 11, 6, 0x3)];
        let old_whole = mesh_dxbc(&binds, &whole_out);
        let new_whole = mesh_dxbc(&binds, &whole_out);
        let old_pair = mesh_dxbc(&binds, &pair_out);
        let new_pair = mesh_dxbc(&binds, &pair_out);
        let wide_whole = mesh_dxbc(&other_binds, &whole_out);

        assert_eq!(mesh_match(true, Stage::Mesh, &old_whole, &new_whole).map(<[u8]>::as_ptr), Some(new_whole.as_ptr()));
        assert!(mesh_match(false, Stage::Mesh, &old_whole, &new_whole).is_none());
        assert!(mesh_match(true, Stage::Pixel, &old_whole, &new_whole).is_none());
        assert!(mesh_match(true, Stage::Mesh, &old_whole, b"").is_none());
        assert!(mesh_match(true, Stage::Mesh, &wide_whole, &new_whole).is_none());
        assert!(mesh_match(true, Stage::Mesh, &old_pair, &new_whole).is_none());

        let (h0, h1) = (TRUNK_FAR_WIND[0].0, TRUNK_FAR_WIND[1].0);
        let table: [(u64, [&[u8]; 2]); 2] = [
            (h0, [&new_whole, &new_pair]),
            (h1, [&new_whole, b""]),
        ];
        assert!(mesh_table_for(&table, true, h0, Stage::Mesh, OWN, &old_whole).is_some());
        assert!(mesh_table_for(&table, true, h0, Stage::Mesh, OWN_PAIR, &old_pair).is_some());
        assert!(mesh_table_for(&table, true, h0, Stage::Mesh, WIDE, &old_whole).is_none());
        assert!(mesh_table_for(&table, true, h0, Stage::Mesh, OWN + ASKS, &old_whole).is_none());
        // Half-compiled hash (pair empty) declines both whole and pair so `ud[4].y` bit 0 never reaches an un-replaced sibling.
        assert!(mesh_table_for(&table, true, h1, Stage::Mesh, OWN, &old_whole).is_none());

        assert_eq!(trunk_far_wind_word_for(Some(h0), [true, false], true), (1, Some(true)));
        assert_eq!(trunk_far_wind_word_for(Some(h0), [true, false], false), (0, Some(false)));
        assert_eq!(trunk_far_wind_word_for(Some(h1), [true, false], true), (0, None));
        assert_eq!(trunk_far_wind_word_for(Some(0x1234), [true, true], true), (0, None));
        assert_eq!(trunk_far_wind_word_for(None, [true, true], true), (0, None));

        if [TRUNK_FAR_WIND_FAST.switch, "XIAOHU_NATIVE_PC_PARTS"].iter().all(|k| std::env::var_os(k).is_none()) {
            for hash in [h0, h1] {
                assert!(beside(hash, Stage::Mesh, OWN, &old_whole).is_none());
                assert!(beside(hash, Stage::Mesh, OWN_PAIR, &old_pair).is_none());
            }
        }

        assert_eq!(trunk_far_wind_said([[0; 2]; 2], [0, 0]), None);
        let line = trunk_far_wind_said([[1, 2], [3, 4]], [80, 20]).unwrap();
        assert!(line.contains("903776ba (1 whole, 2 pair)") && line.contains("fe660f2d (3 whole, 4 pair)") && line.contains("80 draws on, 20 held off"), "{line}");
    }

    #[test]
    fn leaf_far_wind_fast_matches_only_own_and_pair_mesh_forms() {
        use super::super::pack::{ASKS, OWN, OWN_PAIR, WIDE};
        use super::super::values::tests::{container, value};
        let mesh_dxbc = |bindings: &[[u32; 4]], outputs: &[super::super::values::Value]| -> Vec<u8> {
            let osg_box = container(b"OSG1", outputs);
            let osg_body = part(&osg_box, b"OSG1").unwrap();
            let mut psv_body: Vec<u8> = [0u32, bindings.len() as u32, 16].into_iter().flat_map(u32::to_le_bytes).collect();
            for &b in bindings {
                psv_body.extend(b.into_iter().flat_map(u32::to_le_bytes));
            }
            let psv_at = 40u32;
            let osg_at = psv_at + 8 + psv_body.len() as u32;
            let total = osg_at + 8 + osg_body.len() as u32;
            let mut out = b"DXBC".to_vec();
            out.extend([0u8; 20]);
            out.extend([total, 2, psv_at, osg_at].into_iter().flat_map(u32::to_le_bytes));
            out.extend(b"PSV0");
            out.extend((psv_body.len() as u32).to_le_bytes());
            out.extend(psv_body);
            out.extend(b"OSG1");
            out.extend((osg_body.len() as u32).to_le_bytes());
            out.extend(osg_body);
            out
        };
        let binds = [[0, 0, 0, 0], [2, 1, 252, 252], [2, 1, 253, 253], [2, 1, 3, 3], [1, 0, 0, 0]];
        let whole_out = [value("sv_position", 0, 0, 0xf), value("texcoord", 0, 1, 0xf), value("texcoord", 6, 9, 0xf)];
        let pair_out = [value("sv_position", 0, 0, 0xf), value("texcoord", 0, 1, 0xf), value("texcoord", 12, 2, 0x8)];
        let old_whole = mesh_dxbc(&binds, &whole_out);
        let new_whole = mesh_dxbc(&binds, &whole_out);
        let old_pair = mesh_dxbc(&binds, &pair_out);
        let new_pair = mesh_dxbc(&binds, &pair_out);
        let h = LEAF_FAR_WIND.0;

        assert!(leaf_far_wind_for([&new_whole, &new_pair], true, h, Stage::Mesh, OWN, &old_whole).is_some());
        assert!(leaf_far_wind_for([&new_whole, &new_pair], true, h, Stage::Mesh, OWN_PAIR, &old_pair).is_some());
        assert!(leaf_far_wind_for([&new_whole, &new_pair], false, h, Stage::Mesh, OWN, &old_whole).is_none());
        assert!(leaf_far_wind_for([&new_whole, &new_pair], true, h ^ 1, Stage::Mesh, OWN, &old_whole).is_none());
        assert!(leaf_far_wind_for([&new_whole, &new_pair], true, h, Stage::Pixel, OWN, &old_whole).is_none());
        assert!(leaf_far_wind_for([&new_whole, &new_pair], true, h, Stage::Mesh, WIDE, &old_whole).is_none());
        assert!(leaf_far_wind_for([&new_whole, &new_pair], true, h, Stage::Mesh, OWN + ASKS, &old_whole).is_none());
        // Half-compiled (pair empty) declines both forms so `ud[4].y` bit 0 never reaches an un-replaced sibling.
        assert!(leaf_far_wind_for([&new_whole, b""], true, h, Stage::Mesh, OWN, &old_whole).is_none());

        assert_eq!(leaf_far_wind_word_for(Some(h), true, true), (1, Some(true)));
        assert_eq!(leaf_far_wind_word_for(Some(h), true, false), (0, Some(false)));
        assert_eq!(leaf_far_wind_word_for(Some(h), false, true), (0, None));
        assert_eq!(leaf_far_wind_word_for(Some(h ^ 1), true, true), (0, None));
        assert_eq!(leaf_far_wind_word_for(None, true, true), (0, None));

        if [LEAF_FAR_WIND_FAST.switch, SHORT_LEAVES_SWITCH, "XIAOHU_NATIVE_PC_PARTS"].iter().all(|k| std::env::var_os(k).is_none()) {
            assert!(beside(h, Stage::Mesh, OWN, &old_whole).is_none());
            assert!(beside(h, Stage::Mesh, OWN_PAIR, &old_pair).is_none());
        }

        assert_eq!(leaf_far_wind_said([0, 0], [0, 0]), None);
        let line = leaf_far_wind_said([2, 3], [90, 10]).unwrap();
        assert!(line.contains("89a62261 (2 whole, 3 pair)") && line.contains("90 draws on, 10 held off"), "{line}");
    }
}
