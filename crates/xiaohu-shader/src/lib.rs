//! Xbox Series shaders to host shaders.
//!
//! An Xbox Series shader is a standard DXBC container ([`dxbc`]). Its `DXIL`
//! part ([`dxil`]) may carry Xbox additions around the LLVM bitcode: an
//! `XDAT` table before it indexing blobs after it, among them `xbop`
//! (compiler options) and the zlib-compressed GFX10 code. The bitcode may use
//! console-only intrinsics, so the GFX10 code is translated in general.

/// `eprintln!` for this crate without the standard one's panic when the
/// write fails (a closed pipe, a full disk): this crate runs in the
/// title's process, where that panic ends the game. As `xiaohu_core::out`,
/// which this crate does not depend on. Defined before the modules.
/// (Tests keep the standard one, whose lines the test harness captures.)
#[cfg(not(test))]
#[allow(unused_macros)]
macro_rules! eprintln {
    ($($line:tt)*) => {{
        use ::std::io::Write as _;
        let _ = ::std::writeln!(::std::io::stderr().lock(), $($line)*);
    }};
}

#[cfg(test)]
mod accesses;
pub mod bvh;
pub mod dxbc;
pub mod dxil;
pub mod emit;
#[doc(hidden)]
pub mod fx;
pub mod gfx10;
pub mod io;
pub mod ir;
pub mod native;
pub mod places;
pub mod resource;
pub(crate) mod scope;
pub mod spill;
pub mod structure;

pub use dxbc::{Container, FourCC, Part};
pub use dxil::{DxilProgram, ShaderKind, XboxExtras};
pub use native::{
    HwStage, NativeProgram, ResourceType, RootParam, RootType, UsedResource, native_programs,
};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ShaderError {
    #[error("not a DXBC container")]
    NotDxbc,
    #[error("malformed shader: {0}")]
    Malformed(&'static str),
    #[error("GFX10 code at {offset:#x}: {reason}")]
    Isa { offset: usize, reason: &'static str },
    /// Valid code the translator cannot handle yet: an opcode name or a construct.
    #[error("GFX10 code at {offset:#x}: {what} is not supported")]
    Unsupported { offset: usize, what: &'static str },
}

/// Subsystem sources included per-program via [`emit::rules_for`] rather than
/// hashing them into every shader's global key (`emit/rayquery.rs` for CS
/// programs with BVH ray-intersection opcodes, `emit/alike.rs` for
/// `by_hash::ALIKE`, `emit/own_bits.rs` for wave64 CS > 32 threads on wave32
/// hosts, `emit/bitcode/pairs.rs` for `Rule::LanePairs` and for a one-wave
/// wave64 CS with a loop on wave32 hosts, `emit/intersect.rs`
/// for BVH ray-intersection opcodes, `emit/lower/perm.rs` for `v_perm_b32` /
/// `v_movrel*`, and `emit/counted.rs` for shaders with backward branches).
pub(crate) const SCOPED_ALIKE: &str = include_str!("emit/alike.rs");
pub(crate) const SCOPED_OWN_BITS: &str = include_str!("emit/own_bits.rs");
pub(crate) const SCOPED_RAYQUERY: &str = include_str!("emit/rayquery.rs");
pub(crate) const SCOPED_PAIRS: &str = include_str!("emit/bitcode/pairs.rs");
pub(crate) const SCOPED_INTERSECT: &str = include_str!("emit/intersect.rs");
pub(crate) const SCOPED_PERM: &str = include_str!("emit/lower/perm.rs");
pub(crate) const SCOPED_COUNTED: &str = include_str!("emit/counted.rs");
const BARY_GS_SOURCE: &str = include_str!("emit/bary_gs.rs");
const RECT_SOURCE: &str = include_str!("emit/rect.rs");

/// The translator's core sources, by which translations kept on disk tell
/// whether this translator made them (`xiaohu-gpu` `shader_cache`): a
/// rebuild that changed no file here keeps them (the fork xiaohu-amd,
/// 4436f8f1).
///
/// Excluded here (all verified in `tests/sources.rs`):
/// - Data files of rules by hash (`emit/by_hash/*.rs`, `emit/sites/table.rs`):
///   keyed per program via [`emit::rules_for`].
/// - Scoped subsystem implementations ([`scoped_sources`]): keyed per matching
///   program inside [`emit::rules_for`].
/// - Auxiliary/test/non-translator sources ([`aux_sources`]): never executed
///   by [`emit::translate`] or [`emit::translate_quad_masked`].
pub fn sources() -> &'static [&'static str] {
    &[
        include_str!("bvh.rs"),
        include_str!("dxbc.rs"),
        include_str!("dxil.rs"),
        include_str!("emit/bitcode.rs"),
        include_str!("emit/bitcode/d2.rs"),
        include_str!("emit/bitcode/even.rs"),
        include_str!("emit/bitcode/even/every.rs"),
        include_str!("emit/bitcode/opt.rs"),
        include_str!("emit/bitcode/opt/dxil_passes.rs"),
        include_str!("emit/bitcode/opt/fp_class.rs"),
        include_str!("emit/bitcode/opt/fp_clean.rs"),
        include_str!("emit/bitcode/opt/guarded_facts.rs"),
        include_str!("emit/bitcode/opt/known_bits.rs"),
        include_str!("emit/by_hash.rs"),
        include_str!("emit/container.rs"),
        include_str!("emit/direct.rs"),
        include_str!("emit/fp16_probe.rs"),
        include_str!("emit/halves.rs"),
        include_str!("emit/lower.rs"),
        include_str!("emit/lower/fp16.rs"),
        include_str!("emit/lower/dot.rs"),
        include_str!("emit/made.rs"),
        include_str!("emit/mod.rs"),
        include_str!("emit/sampler.rs"),
        include_str!("emit/shader.rs"),
        include_str!("emit/sites.rs"),
        include_str!("emit/threading.rs"),
        include_str!("emit/wave.rs"),
        include_str!("fx.rs"),
        include_str!("gfx10/fields.rs"),
        include_str!("gfx10/mod.rs"),
        include_str!("gfx10/opcodes.rs"),
        include_str!("gfx10/sp3.rs"),
        include_str!("io.rs"),
        include_str!("ir.rs"),
        include_str!("lib.rs"),
        include_str!("native.rs"),
        include_str!("resource.rs"),
        include_str!("scope.rs"),
        include_str!("spill.rs"),
        include_str!("structure.rs"),
    ]
}

/// Optional translation subsystems hashed per-program in [`emit::rules_for`]
/// rather than globally in [`sources`].
pub fn scoped_sources() -> &'static [&'static str] {
    &[
        SCOPED_ALIKE,
        SCOPED_OWN_BITS,
        SCOPED_RAYQUERY,
        SCOPED_PAIRS,
        SCOPED_INTERSECT,
        SCOPED_PERM,
        SCOPED_COUNTED,
    ]
}

/// Crate source files outside shader translation (`emit::translate` /
/// `emit::translate_quad_masked`): offline tests, host D3D12 test runner,
/// DXIL validator wrapper, the synthetic geometry shaders `rect_list_gs` and
/// `barycentric_gs`, the tests in `emit/lower_tests.rs`, and what only looks at a
/// program's code without translating it (`places.rs`, `accesses.rs`).
pub fn aux_sources() -> &'static [&'static str] {
    &[
        include_str!("accesses.rs"),
        BARY_GS_SOURCE,
        include_str!("emit/buffer_tests.rs"),
        include_str!("emit/host.rs"),
        include_str!("emit/loop_exit_tests.rs"),
        include_str!("emit/lower_tests.rs"),
        include_str!("emit/rayquery_tests.rs"),
        include_str!("emit/sampler_tests.rs"),
        RECT_SOURCE,
        include_str!("emit/structural_tests.rs"),
        include_str!("emit/tail_tests.rs"),
        include_str!("emit/validator.rs"),
        include_str!("places.rs"),
    ]
}

/// Sources that can alter a warm pipeline: all translator sources and rule
/// data, plus the synthetic geometry shader used by pipeline creation.
pub fn manifest_sources() -> &'static [&'static str] {
    static SOURCES: std::sync::LazyLock<Vec<&'static str>> = std::sync::LazyLock::new(|| {
        let data = [
            include_str!("emit/by_hash/alike.rs"),
            include_str!("emit/by_hash/batched_lane_reads.rs"),
            include_str!("emit/by_hash/bounded_scalar_reads.rs"),
            include_str!("emit/by_hash/chosen_samplers.rs"),
            include_str!("emit/by_hash/code.rs"),
            include_str!("emit/by_hash/counted_views.rs"),
            include_str!("emit/by_hash/defrag_scan.rs"),
            include_str!("emit/by_hash/exchanged_adds.rs"),
            include_str!("emit/by_hash/fenced_meetings.rs"),
            include_str!("emit/by_hash/fog_tile_bounds.rs"),
            include_str!("emit/by_hash/half_wave_lds.rs"),
            include_str!("emit/by_hash/idle_lds_reads.rs"),
            include_str!("emit/by_hash/ordered_views.rs"),
            include_str!("emit/by_hash/own_barriers.rs"),
            include_str!("emit/by_hash/rounded_point_samples.rs"),
            include_str!("emit/by_hash/rules.rs"),
            include_str!("emit/by_hash/stripped_gone.rs"),
            include_str!("emit/by_hash/tile_balance_clamp.rs"),
            include_str!("emit/by_hash/whole.rs"),
        ];
        sources()
            .iter()
            .chain(scoped_sources())
            .copied()
            .chain([BARY_GS_SOURCE, RECT_SOURCE])
            .chain(data)
            .collect()
    });
    &SOURCES
}

/// The switches the translation of a shader reads (`XIAOHU_...` / `VICTORY_...`):
/// part of what a kept translation was made with.
pub const SWITCHES: &[&str] = &[
    "XIAOHU_AMD_BVH_FENCES",
    "VICTORY_AMD_BVH_FENCES",
    "XIAOHU_AMD_COHERENT_VIEWS",
    "VICTORY_AMD_COHERENT_VIEWS",
    "XIAOHU_AMD_HEAP_FIRST_LANE",
    "VICTORY_AMD_HEAP_FIRST_LANE",
    "XIAOHU_AMD_HEAP_INDEX_SPLIT",
    "VICTORY_AMD_HEAP_INDEX_SPLIT",
    "XIAOHU_AMD_JOIN_EDGES",
    "VICTORY_AMD_JOIN_EDGES",
    "XIAOHU_AMD_LOOP_EXIT",
    "VICTORY_AMD_LOOP_EXIT",
    "XIAOHU_AMD_NO_LIVE_QUADS",
    "VICTORY_AMD_NO_LIVE_QUADS",
    "XIAOHU_AMD_RQ_LANE_GUARD",
    "VICTORY_AMD_RQ_LANE_GUARD",
    "XIAOHU_AMD_SCALAR_CLAMP",
    "VICTORY_AMD_SCALAR_CLAMP",
    "XIAOHU_AMD_WAVE32_FALLBACK",
    "VICTORY_AMD_WAVE32_FALLBACK",
    "XIAOHU_AMD_WAVE32_LANE_MASK",
    "VICTORY_AMD_WAVE32_LANE_MASK",
    "XIAOHU_BVH_MISS",
    "XIAOHU_BVH_MISS_SHADE",
    "VICTORY_BVH_MISS_SHADE",
    "XIAOHU_HW_RT",
    "XIAOHU_HW_RT_LIFT",
    "XIAOHU_HWRT_MIN_T",
    "XIAOHU_DEFER_DISCARDS",
    "VICTORY_DEFER_DISCARDS",
    "XIAOHU_DIRECT_BINDINGS",
    "VICTORY_DIRECT_BINDINGS",
    "XIAOHU_DXIL_OPT",
    "VICTORY_DXIL_OPT",
    "XIAOHU_EARLY_DEPTH_RECOVER",
    "VICTORY_EARLY_DEPTH_RECOVER",
    "XIAOHU_EVEN_BARRIERS",
    "VICTORY_EVEN_BARRIERS",
    "XIAOHU_EXTRA_SHADER_FIXES",
    "VICTORY_EXTRA_SHADER_FIXES",
    "XIAOHU_FAST_MED3",
    "XIAOHU_HOST_F32TOF16",
    "XIAOHU_HOST_NATIVE16",
    "XIAOHU_SUN_TILE_PACK",
    "VICTORY_SUN_TILE_PACK",
    "XIAOHU_LIGHT_WALK_CAP",
    "VICTORY_LIGHT_WALK_CAP",
    "XIAOHU_LOOP_REPORT",
    "XIAOHU_MESH_EDGE_FLAGS",
    "XIAOHU_MESH_FOLD",
    "VICTORY_MESH_FOLD",
    "XIAOHU_MESH_FLAT",
    "XIAOHU_NAN_SCRUB",
    "VICTORY_NAN_SCRUB",
    "XIAOHU_NVIDIA_USER_ZERO",
    "VICTORY_NVIDIA_USER_ZERO",
    "XIAOHU_NVIDIA_PROMOTED_ZERO",
    "VICTORY_NVIDIA_PROMOTED_ZERO",
    "XIAOHU_QUAD_MASK_ZERO",
    "VICTORY_QUAD_MASK_ZERO",
    "XIAOHU_DERIV_LANES",
    "VICTORY_DERIV_LANES",
    "XIAOHU_ROAD_SAMPLE_GRAD",
    "VICTORY_ROAD_SAMPLE_GRAD",
    "XIAOHU_SHADER_CFG_SIMPLIFY",
    "VICTORY_SHADER_CFG_SIMPLIFY",
    "XIAOHU_SHADER_FLOAT_BITCAST_OPT",
    "VICTORY_SHADER_FLOAT_BITCAST_OPT",
    "XIAOHU_SHADER_KNOWN_BITS",
    "VICTORY_SHADER_KNOWN_BITS",
    "XIAOHU_SHADER_FP_CLEAN",
    "VICTORY_SHADER_FP_CLEAN",
    "XIAOHU_SHADER_FP_CLASS",
    "VICTORY_SHADER_FP_CLASS",
    "XIAOHU_SHADER_WAVE_MEM_OPT",
    "VICTORY_SHADER_WAVE_MEM_OPT",
    "XIAOHU_SHADER_WAVE_UNIFORM",
    "VICTORY_SHADER_WAVE_UNIFORM",
    "XIAOHU_SHADER_PLAIN_BRANCH",
    "VICTORY_SHADER_PLAIN_BRANCH",
    "XIAOHU_PS_KEEP_WATERFALL",
    "VICTORY_PS_KEEP_WATERFALL",
    "XIAOHU_SHADER_LOOP_LIMIT",
    "XIAOHU_SHADER_OPT",
    "XIAOHU_SHADER_D2",
    "VICTORY_SHADER_D2",
    "XIAOHU_TESS_MESH_FIX",
    "VICTORY_TESS_MESH_FIX",
    "XIAOHU_SPARSE_TARGETS",
    "VICTORY_SPARSE_TARGETS",
    "XIAOHU_PAIRED_CHANNELS",
    "VICTORY_PAIRED_CHANNELS",
    "XIAOHU_T252_ONCE",
    "VICTORY_T252_ONCE",
    "XIAOHU_SHIFT_MAX",
    "VICTORY_SHIFT_MAX",
    "XIAOHU_NATIVE_BFE",
    "VICTORY_NATIVE_BFE",
    "XIAOHU_USER_DATA_DENSE",
    "XIAOHU_USER_TABLE_WORDS",
    "XIAOHU_SHIFT_WORDS",
    "XIAOHU_USER_TABLE_HOT",
    "XIAOHU_WIDE_JOINS_ANY_GROUP",
    // Loop-invariant constant-buffer hoisting (`emit::bitcode::opt`) and the
    // M0 waterfall collapse (`resource`): both change the emitted DXIL.
    "XIAOHU_LICM_CBUF",
    "VICTORY_LICM_CBUF",
    "XIAOHU_MOVREL_WATERFALL",
    "VICTORY_MOVREL_WATERFALL",
];
